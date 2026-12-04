//! The ledger of leader actions on ClickHouse (contract 11.7 and 13.2): every delete, partition drop and mask
//! application is a row of `lifecycle_actions`, recorded as issued under the fencing token before it is sent.
//!
//! [`advance`] moves every open action one step: it issues what is planned, polls what is issued, marks what
//! a mask application covered and verifies what was masked. A step is one fenced transaction, and the store
//! call between two steps is idempotent, so a leader that stops anywhere leaves a row the next leader
//! continues from. Mutations of one table and partition never overlap: the store names a mutation by its
//! table and partition only (contract 8.9), so the next action of a pair waits for the one before it.
//!
//! A step of a purge of a project deletion also tells the request what happened, in the transaction that records the
//! step ([`told`]): while the request is logged or applied, where rows of the project keep landing after its delete;
//! in every state, each purge of the purge sweep that deleted rows; once it has completed, one that was given up.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crucible_auth::stored_project_scope;
use crucible_control::{ActionKind, ActionState, DeletionRequest, LifecycleAction, TxError};
use crucible_env::{MutationId, MutationStatus, StoreError, TelemetryStore};
use crucible_jobs::{JobError, JobResult, LeaderCtx};
use crucible_records::{
    DeletionRequestId, DeletionState, PartitionId, ProjectId, ProjectScope, TableId, Timestamp,
    Uuid, WalEpoch,
};

use crate::config::LifecycleConfig;
use crate::deletion::{Progress, Purges};
use crate::detail::{self, Call, Detail};
use crate::sweep::{next_pass_within, with_note};

/// The most actions one run moves. The rest wait for the next run, 30 s later.
const MAX_STEPS_PER_RUN: usize = 500;

/// What the lifecycle jobs share.
#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) telemetry: Arc<dyn TelemetryStore>,
    pub(crate) subjects: Arc<dyn crate::Subjects>,
    pub(crate) exports: Option<crucible_export::ExportObjects>,
    /// The WAL epoch of this server, which names it in what a deletion request records about its own disk.
    pub(crate) server: WalEpoch,
    pub(crate) config: LifecycleConfig,
}

/// Where an action acts and for whom.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Place {
    pub(crate) table: TableId,
    pub(crate) partition: PartitionId,
    /// The project whose rows a delete removes.
    pub(crate) project_id: Option<ProjectId>,
    /// The deletion request the action belongs to.
    pub(crate) request_id: Option<DeletionRequestId>,
}

/// A new action row, planned and not yet issued.
pub(crate) fn planned(
    id: Uuid,
    now: Timestamp,
    key: String,
    kind: ActionKind,
    place: Place,
    detail: &Detail,
) -> LifecycleAction {
    LifecycleAction {
        id,
        key,
        kind,
        table: place.table,
        partition: place.partition,
        project_id: place.project_id,
        request_id: place.request_id,
        detail: detail.to_text(),
        state: ActionState::Planned,
        fencing_token: 0,
        mutation: None,
        attempts: 0,
        created_at: now,
        updated_at: now,
    }
}

/// Records planned actions, in fenced transactions of at most 50 rows. Returns how many were new.
pub(crate) async fn plan(
    ctx: &LeaderCtx,
    actions: Vec<LifecycleAction>,
) -> Result<usize, JobError> {
    let mut new = 0;
    let mut actions = actions.into_iter().peekable();
    while actions.peek().is_some() {
        let batch: Vec<LifecycleAction> = actions.by_ref().take(50).collect();
        new += ctx
            .fenced(move |tx| {
                Box::pin(async move {
                    let mut new = 0;
                    for action in &batch {
                        new += usize::from(tx.lifecycle().plan_action(action).await?);
                    }
                    Ok(new)
                })
            })
            .await?;
    }
    Ok(new)
}

/// How the key of a purge that the purge sweep plans begins.
pub(crate) const SWEPT: &str = "sweep:";
/// How the note begins that a purge of a logged or applied project deletion leaves when it finds rows of the project
/// again after its delete.
pub(crate) const LANDED_AGAIN: &str = "rows of the project landed again in ";
/// How the note begins that a purge of the purge sweep leaves on a completed project deletion when it is given up.
const GIVEN_UP: &str = "the purge of rows of the project that landed after its purge, in ";

/// What a step of a purge of a project deletion tells its request (contract 13.4).
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Told {
    /// The purge's delete finished: it deleted the rows it was planned for.
    Ran,
    /// The purge dropped its partition, which is verified as it returns.
    Dropped,
    /// The purge is verified after the mask cycle.
    Verified,
    /// The purge was given up after this many attempts, for this reason.
    GivenUp(u32, String),
    /// The purge's partition holds rows of its project again after its delete, and the purge runs again.
    LandedAgain,
}

/// The request as `told` leaves it, by a step of its purge `action` at `now`; `None` when it does not change
/// (contract 13.4). The purges that the purge sweep plans tell their request in every state: each one that deleted
/// rows counts one more late purge, at `now`, so a request that waits at `verified` while the sweep passes counts them
/// too; one given up leaves a completed request a note with the table, the partition, the attempts and why, which a
/// later purge of that table and partition takes away once it is verified, so the note stays while the partition can
/// still hold the rows. A purge that finds rows of its project again leaves a logged or applied request a note of
/// where and when, in place of the one before; the executor takes it away when the request leaves `applied`.
pub(crate) fn told(
    request: &DeletionRequest,
    action: &LifecycleAction,
    told: &Told,
    now: Timestamp,
    config: &LifecycleConfig,
) -> Option<DeletionRequest> {
    let swept = action.key.starts_with(SWEPT);
    let mut next = request.clone();
    match told {
        Told::Ran | Told::Dropped | Told::Verified if swept => {
            if matches!(told, Told::Ran | Told::Dropped) {
                let mut progress = Progress::parse(&request.places);
                progress.late = progress.late.saturating_add(1);
                progress.late_at = Some(now.micros());
                next.places = progress.to_text();
            }
            let there = format!(
                "{GIVEN_UP}{} partition {},",
                action.table.name(),
                action.partition
            );
            if matches!(told, Told::Dropped | Told::Verified)
                && request
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains(&there))
            {
                next.error = with_note(request.error.as_deref(), GIVEN_UP, None);
            }
        }
        Told::GivenUp(attempts, why) if swept && request.state == DeletionState::Completed => {
            let note = format!(
                "{GIVEN_UP}{} partition {}, was given up after {attempts} attempts ({why}); the purge sweep purges \
                 them again at its next pass, within {}",
                action.table.name(),
                action.partition,
                next_pass_within(config, request.requested_at, now)
            );
            next.error = with_note(request.error.as_deref(), GIVEN_UP, Some(&note));
        }
        Told::LandedAgain
            if matches!(
                request.state,
                DeletionState::Logged | DeletionState::Applied
            ) =>
        {
            let note = format!(
                "{LANDED_AGAIN}{} partition {} after its delete (last found at {now}), so the purge runs again at \
                 each mask cycle until they stop; a server that cannot reach Postgres keeps accepting the keys it \
                 last loaded, the project's revoked keys among them, under auth.pg_outage_mode = \"fail_open\" (the \
                 default): check that every server reaches Postgres",
                action.table.name(),
                action.partition
            );
            next.error = with_note(request.error.as_deref(), LANDED_AGAIN, Some(&note));
        }
        _ => {}
    }
    (next != *request).then_some(DeletionRequest {
        updated_at: now,
        ..next
    })
}

/// Whether the next action of the same table and partition may go on in this run.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pair {
    Free,
    Busy,
}

/// The scopes of the projects that the actions of one run touch.
#[derive(Default)]
struct Scopes(BTreeMap<ProjectId, Option<ProjectScope>>);

impl Scopes {
    async fn of(
        &mut self,
        ctx: &LeaderCtx,
        project_id: Option<ProjectId>,
    ) -> Result<Option<ProjectScope>, JobError> {
        let Some(project_id) = project_id else {
            return Ok(None);
        };
        if let Some(scope) = self.0.get(&project_id) {
            return Ok(*scope);
        }
        let project = ctx.store().projects().get(project_id).await?;
        let scope = project.and_then(|project| stored_project_scope(&project).ok());
        self.0.insert(project_id, scope);
        Ok(scope)
    }
}

struct Run<'a> {
    ctx: &'a LeaderCtx,
    shared: &'a Shared,
    scopes: Scopes,
    purges: Purges,
    /// The open actions by id, as this run last wrote them.
    open: BTreeMap<Uuid, LifecycleAction>,
}

impl Run<'_> {
    fn now(&self) -> Timestamp {
        self.ctx.env.clock.wall_now()
    }

    /// One fenced transaction that writes `rows`.
    async fn write(&mut self, rows: Vec<LifecycleAction>) -> Result<(), JobError> {
        let batch = rows.clone();
        self.ctx
            .fenced(move |tx| {
                Box::pin(async move {
                    for row in &batch {
                        tx.lifecycle().update_action(row).await?;
                    }
                    Ok(())
                })
            })
            .await?;
        for row in rows {
            self.open.insert(row.id, row);
        }
        Ok(())
    }

    /// One fenced transaction that writes `row`, a step of a purge of a project deletion, and what the step tells the
    /// request ([`told`]), which it reads in the same transaction. A step that can tell the request nothing is written
    /// alone.
    async fn write_told(&mut self, row: LifecycleAction, said: Told) -> Result<(), JobError> {
        let (Some(project_id), Some(request_id)) = (row.project_id, row.request_id) else {
            return self.write(vec![row]).await;
        };
        if said != Told::LandedAgain && !row.key.starts_with(SWEPT) {
            return self.write(vec![row]).await;
        }
        let (written, now, config) = (row.clone(), self.now(), self.shared.config);
        self.ctx
            .fenced(move |tx| {
                Box::pin(async move {
                    tx.lifecycle().update_action(&written).await?;
                    if let Some(request) = tx.lifecycle().request(project_id, request_id).await?
                        && let Some(next) = told(&request, &written, &said, now, &config)
                    {
                        tx.lifecycle().update_request(&next).await?;
                    }
                    Ok(())
                })
            })
            .await?;
        self.open.insert(row.id, row);
        Ok(())
    }

    fn next(&self, action: &LifecycleAction, state: ActionState) -> LifecycleAction {
        LifecycleAction {
            state,
            updated_at: self.now(),
            ..action.clone()
        }
    }

    /// A definite failure: the action is planned again, or given up once its attempts have run out.
    async fn failed(&mut self, action: &LifecycleAction, why: &str) -> Result<Pair, JobError> {
        let attempts = action.attempts.saturating_add(1);
        let given_up = attempts >= self.shared.config.max_attempts;
        let state = if given_up {
            ActionState::Failed
        } else {
            ActionState::Planned
        };
        if given_up {
            tracing::warn!(
                action = %action.key, table = action.table.name(), partition = %action.partition,
                attempts, why,
                "a lifecycle action was given up after its attempts ran out; it stays in \
                 lifecycle_actions as failed for an operator to inspect"
            );
        } else {
            tracing::debug!(action = %action.key, attempts, why, "a lifecycle action failed and is planned again");
        }
        let row = LifecycleAction {
            attempts,
            mutation: None,
            ..self.next(action, state)
        };
        if given_up {
            self.write_told(row, Told::GivenUp(attempts, why.to_owned()))
                .await?;
        } else {
            self.write(vec![row]).await?;
        }
        Ok(Pair::Free)
    }

    /// A purge whose partition holds rows of its project again after its delete ran and the mask removed what it
    /// deleted: those rows arrived after the delete, and a purge takes every row of its project whatever its arrival
    /// (contract 13.4), so it is planned again, with its attempts as they were. Rows that keep landing therefore keep
    /// the purge going rather than give it up, and it is verified once a check finds the partition without them. A
    /// logged or applied request says where they landed and when ([`told`]).
    async fn again(&mut self, action: &LifecycleAction) -> Result<Pair, JobError> {
        tracing::debug!(
            action = %action.key, table = action.table.name(), partition = %action.partition,
            "rows of a deleted project landed after its purge; the purge runs again"
        );
        let row = LifecycleAction {
            mutation: None,
            ..self.next(action, ActionState::Planned)
        };
        self.write_told(row, Told::LandedAgain).await?;
        Ok(Pair::Free)
    }

    /// Sends the action's call to the store, after recording it as issued under the fencing token. A purge of a
    /// project deletion is recorded and sent as a drop or a delete, whichever its partition allows now.
    async fn issue(&mut self, action: &LifecycleAction) -> Result<Pair, JobError> {
        let kind = self.purges.kind(self.ctx, self.shared, action).await?;
        let action = &LifecycleAction {
            kind,
            ..action.clone()
        };
        let scope = self.scopes.of(self.ctx, action.project_id).await?;
        let call = match detail::call(action, scope) {
            Ok(call) => call,
            Err(error) => {
                // A row that cannot be built will not build later either.
                let row = LifecycleAction {
                    attempts: self.shared.config.max_attempts,
                    ..self.next(action, ActionState::Failed)
                };
                tracing::warn!(action = %action.key, %error, "a lifecycle action cannot be built and is given up");
                self.write(vec![row]).await?;
                return Ok(Pair::Free);
            }
        };
        let lease = self.ctx.lease()?;
        let issued = LifecycleAction {
            fencing_token: lease.fencing_token,
            mutation: None,
            ..self.next(action, ActionState::Issued)
        };
        let telemetry = Arc::clone(&self.shared.telemetry);
        let send = move || async move {
            match call {
                Call::Delete(plan) => telemetry.delete(plan).await.map(Some),
                Call::Drop(table, partition) => telemetry
                    .drop_partition(table, partition)
                    .await
                    .map(|()| None),
                Call::Mask(table, partition) => telemetry
                    .apply_deleted_mask(table, partition)
                    .await
                    .map(Some),
            }
        };
        let answer = if self.shared.config.issues_unfenced() {
            send().await
        } else {
            let record = issued.clone();
            let answer = self
                .ctx
                .issue(
                    move |tx| {
                        Box::pin(async move {
                            tx.lifecycle().update_action(&record).await?;
                            Ok(())
                        })
                    },
                    |_lease| send(),
                )
                .await?;
            self.open.insert(issued.id, issued.clone());
            answer
        };
        match answer {
            Ok(None) => {
                // A drop is whole when it returns: nothing is left to mask or to count.
                self.write_told(self.next(&issued, ActionState::Verified), Told::Dropped)
                    .await?;
                Ok(Pair::Free)
            }
            Ok(Some(mutation)) => self.poll(&issued, &mutation).await,
            // The outcome is unknown and the call is idempotent: the row stays issued without a mutation
            // and is sent again by the next run.
            Err(StoreError::Unavailable(_)) => Ok(Pair::Busy),
            Err(error) => self.failed(&issued, &error.to_string()).await,
        }
    }

    /// Asks the store where the action's mutation stands and records the answer.
    async fn poll(
        &mut self,
        action: &LifecycleAction,
        mutation: &MutationId,
    ) -> Result<Pair, JobError> {
        let named = LifecycleAction {
            mutation: Some(mutation.name().to_owned()),
            ..action.clone()
        };
        match self.shared.telemetry.mutation_status(mutation).await {
            Ok(MutationStatus::Done) => {
                self.write_told(self.next(&named, ActionState::Done), Told::Ran)
                    .await?;
                Ok(Pair::Free)
            }
            Ok(MutationStatus::Failed { code, reason }) => {
                self.failed(&named, &format!("mutation failed ({code}): {reason}"))
                    .await
            }
            Ok(MutationStatus::Pending) | Err(_) => {
                if action.mutation != named.mutation {
                    self.write(vec![self.next(&named, ActionState::Issued)])
                        .await?;
                }
                Ok(Pair::Busy)
            }
        }
    }

    /// A finished mask application: the deletes it covered are masked, and the mask itself is done with.
    async fn masked(&mut self, mask: &LifecycleAction) -> Result<Pair, JobError> {
        let covers = Detail::parse(&mask.detail)
            .map(|detail| detail.covers())
            .unwrap_or_default();
        let mut rows = vec![self.next(mask, ActionState::Verified)];
        for id in covers {
            if let Some(delete) = self.open.get(&id)
                && delete.state == ActionState::Done
            {
                rows.push(self.next(delete, ActionState::Masked));
            }
        }
        self.write(rows).await?;
        Ok(Pair::Free)
    }

    /// Verifies a masked delete (contract 13.3, step 7): no part of the partition carries a delete mask and
    /// no row matches the delete's predicate.
    async fn verify(&mut self, action: &LifecycleAction) -> Result<Pair, JobError> {
        let telemetry = &self.shared.telemetry;
        let Ok(masked) = telemetry.masked_parts(action.table, action.partition).await else {
            return Ok(Pair::Free);
        };
        if masked > 0 {
            // A later delete masked rows of the partition again: the next cycle's mask covers this one too.
            self.write(vec![self.next(action, ActionState::Done)])
                .await?;
            return Ok(Pair::Free);
        }
        let Some(scope) = self.scopes.of(self.ctx, action.project_id).await? else {
            return self.failed(action, "the action's project is gone").await;
        };
        // A purge is verified by the project's presence: no visible row of it is left in the partition.
        if Detail::parse(&action.detail).is_ok_and(|detail| detail.by_presence()) {
            return match telemetry
                .partition_projects(action.table, action.partition)
                .await
            {
                Ok(listed) if !listed.contains(&scope.project_id()) => {
                    self.write_told(self.next(action, ActionState::Verified), Told::Verified)
                        .await?;
                    Ok(Pair::Free)
                }
                Ok(_) => self.again(action).await,
                // The store did not answer: the next run asks again.
                Err(_) => Ok(Pair::Free),
            };
        }
        let plan = match detail::verification(action, scope, self.shared.config.granularity) {
            Ok(plan) => plan,
            Err(error) => return self.failed(action, &error.to_string()).await,
        };
        let rows = match telemetry.execute(plan).await {
            Ok(stream) => stream.rows().await,
            Err(error) => Err(error),
        };
        match rows {
            Ok(rows) if rows.is_empty() => {
                self.write(vec![self.next(action, ActionState::Verified)])
                    .await?;
                Ok(Pair::Free)
            }
            Ok(_) => self.failed(action, "rows match the delete again").await,
            // The store did not answer: the next run asks again.
            Err(_) => Ok(Pair::Free),
        }
    }

    async fn step(&mut self, action: &LifecycleAction) -> Result<Pair, JobError> {
        match (action.kind, action.state, &action.mutation) {
            (_, ActionState::Planned, _) | (_, ActionState::Issued, None) => {
                self.issue(action).await
            }
            (_, ActionState::Issued, Some(name)) => {
                let mutation = MutationId::new(action.table, name.clone());
                self.poll(action, &mutation).await
            }
            (ActionKind::Mask, ActionState::Done, _) => self.masked(action).await,
            (ActionKind::Drop, ActionState::Done, _) => {
                self.write_told(self.next(action, ActionState::Verified), Told::Verified)
                    .await?;
                Ok(Pair::Free)
            }
            (ActionKind::Delete, ActionState::Masked, _) => self.verify(action).await,
            // A finished delete waits for the mask cycle; a masked drop or mask does not exist.
            (_, ActionState::Done | ActionState::Masked, _)
            | (_, ActionState::Verified | ActionState::Failed, _) => Ok(Pair::Free),
        }
    }
}

/// Moves every open action one step, oldest first. Errors of the control store end the run; the job runs
/// again at its next cadence.
pub(crate) async fn advance(ctx: &LeaderCtx, shared: &Shared) -> JobResult {
    let actions = ctx.store().lifecycle().open_actions().await?;
    if actions.is_empty() {
        return Ok(());
    }
    let mut run = Run {
        ctx,
        shared,
        scopes: Scopes::default(),
        purges: Purges::default(),
        open: actions.iter().map(|a| (a.id, a.clone())).collect(),
    };
    let mut busy: BTreeSet<(TableId, PartitionId)> = BTreeSet::new();
    let mut steps = 0;
    for listed in &actions {
        let pair = (listed.table, listed.partition);
        if busy.contains(&pair) {
            continue;
        }
        // An earlier step of this run may have changed the row (a mask marks the deletes it covered).
        let Some(action) = run.open.get(&listed.id).cloned() else {
            continue;
        };
        // A delete that waits for the mask cycle costs nothing and does not count.
        if !(action.kind == ActionKind::Delete && action.state == ActionState::Done) {
            steps += 1;
        }
        match run.step(&action).await {
            Ok(Pair::Free) => {}
            Ok(Pair::Busy) => {
                busy.insert(pair);
            }
            Err(JobError::LeaseLost) => return Err(JobError::LeaseLost),
            Err(JobError::Store(error)) if !matches!(error, TxError::Invalid(_)) => {
                // The control store is failing: every further step would fail the same way.
                return Err(JobError::Store(error));
            }
            Err(error) => {
                tracing::warn!(action = %action.key, %error, "a lifecycle action could not be moved");
                busy.insert(pair);
            }
        }
        if steps >= MAX_STEPS_PER_RUN {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crucible_records::ProjectId;

    use super::*;

    fn request(state: DeletionState, error: Option<&str>) -> DeletionRequest {
        DeletionRequest {
            state,
            error: error.map(str::to_owned),
            ..DeletionRequest::project(
                DeletionRequestId::from_bytes([2; 16]),
                ProjectId::from_bytes([1; 16]),
                Timestamp::from_micros(86_400_000_000),
                "user:test".to_owned(),
            )
        }
    }

    fn purge(key: &str, table: TableId, partition: &str) -> LifecycleAction {
        planned(
            Uuid::from_bytes([3; 16]),
            Timestamp::EPOCH,
            key.to_owned(),
            ActionKind::Delete,
            Place {
                table,
                partition: PartitionId::parse(partition).unwrap(),
                project_id: Some(ProjectId::from_bytes([1; 16])),
                request_id: Some(DeletionRequestId::from_bytes([2; 16])),
            },
            &Detail::Purge,
        )
    }

    /// Contract 13.4: a purge of the purge sweep counts on its request once it deleted rows, in every state of the
    /// request, so one that waits at `verified` while the sweep passes counts it too; one given up leaves a completed
    /// request a note that a later purge of the same table and partition takes away once it is verified, and no other
    /// purge does; a purge of the deletion itself counts nothing.
    #[test]
    fn a_late_purge_tells_its_request_what_it_did() {
        let config = LifecycleConfig::default();
        let now = Timestamp::from_micros(2 * 86_400_000_000);
        let swept = purge(
            "sweep:r:span_core:20270115:7",
            TableId::SpanCore,
            "20270115",
        );
        let completed = request(DeletionState::Completed, None);
        let ran = told(&completed, &swept, &Told::Ran, now, &config).unwrap();
        let progress = Progress::parse(&ran.places);
        assert_eq!((progress.late, progress.late_at), (1, Some(now.micros())));
        assert_eq!(ran.updated_at, now);
        assert!(
            told(
                &request(DeletionState::Failed, None),
                &swept,
                &Told::Ran,
                now,
                &config
            )
            .is_some()
        );
        for open in [
            DeletionState::Logged,
            DeletionState::Applied,
            DeletionState::Verified,
        ] {
            let counted = told(&request(open, None), &swept, &Told::Ran, now, &config);
            let late = counted.map(|request| Progress::parse(&request.places).late);
            assert_eq!(late, Some(1), "{open:?}");
        }
        let own = purge(
            "deletion:r:purge:span_core:20270115",
            TableId::SpanCore,
            "20270115",
        );
        assert_eq!(told(&completed, &own, &Told::Ran, now, &config), None);

        let why = "the telemetry store refused the statement (code 241): memory limit exceeded"
            .to_owned();
        let noted = told(
            &completed,
            &swept,
            &Told::GivenUp(8, why.clone()),
            now,
            &config,
        )
        .unwrap();
        assert_eq!(
            noted.error.as_deref(),
            Some(
                "the purge of rows of the project that landed after its purge, in span_core partition 20270115, was \
                 given up after 8 attempts (the telemetry store refused the statement (code 241): memory limit \
                 exceeded); the purge sweep purges them again at its next pass, within 1 h"
            )
        );
        let failed = request(
            DeletionState::Failed,
            Some("the delete on span_core partition 20270114 was given up"),
        );
        assert_eq!(
            told(&failed, &swept, &Told::GivenUp(8, why), now, &config),
            None
        );

        let other = purge(
            "sweep:r:trace_stats:20270115:7",
            TableId::TraceStats,
            "20270115",
        );
        let ran_elsewhere = told(&noted, &other, &Told::Verified, now, &config);
        assert_eq!(
            ran_elsewhere, None,
            "a purge of another table took the note away"
        );
        let elsewhere = purge(
            "sweep:r:span_core:20270116:8",
            TableId::SpanCore,
            "20270116",
        );
        assert_eq!(
            told(&noted, &elsewhere, &Told::Verified, now, &config),
            None
        );
        let again = purge(
            "sweep:r:span_core:20270115:8",
            TableId::SpanCore,
            "20270115",
        );
        assert_eq!(
            told(&noted, &again, &Told::Verified, now, &config)
                .unwrap()
                .error,
            None
        );
        let dropped = told(&noted, &again, &Told::Dropped, now, &config).unwrap();
        assert_eq!(
            (dropped.error, Progress::parse(&dropped.places).late),
            (None, 1)
        );
    }

    /// Contract 13.4: a purge that finds rows of its project again leaves a logged or applied request a note of where
    /// and when, in place of the one before and in front of the sweep's part, and leaves a request that has ended as
    /// it is.
    #[test]
    fn rows_that_land_again_are_named_on_an_open_request_only() {
        let config = LifecycleConfig::default();
        let now = Timestamp::from_micros(2 * 86_400_000_000);
        let own = purge(
            "deletion:r:purge:span_core:20270115",
            TableId::SpanCore,
            "20270115",
        );
        let applied = told(
            &request(DeletionState::Applied, None),
            &own,
            &Told::LandedAgain,
            now,
            &config,
        )
        .unwrap();
        let note = applied.error.clone().unwrap();
        assert!(
            note.starts_with(&format!(
                "rows of the project landed again in span_core partition 20270115 after its delete (last found at {now})"
            )) && note.ends_with("check that every server reaches Postgres"),
            "{note}"
        );
        let sweep = "the purge sweep could not check trace_stats (x) and purged what the project's other tables held; \
                     it checks again at its next pass, within 1 h";
        let swept = request(DeletionState::Logged, Some(&format!("{note}; {sweep}")));
        let later = Timestamp::from_micros(3 * 86_400_000_000);
        let other = purge(
            "deletion:r:purge:trace_stats:20270116",
            TableId::TraceStats,
            "20270116",
        );
        let replaced = told(&swept, &other, &Told::LandedAgain, later, &config)
            .unwrap()
            .error
            .unwrap();
        assert!(
            replaced
                .starts_with("rows of the project landed again in trace_stats partition 20270116")
                && replaced.ends_with(sweep)
                && !replaced.contains("span_core"),
            "{replaced}"
        );
        for ended in [
            DeletionState::Completed,
            DeletionState::Failed,
            DeletionState::Verified,
        ] {
            assert_eq!(
                told(
                    &request(ended, None),
                    &own,
                    &Told::LandedAgain,
                    now,
                    &config
                ),
                None
            );
        }
    }
}
