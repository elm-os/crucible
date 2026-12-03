//! What the API asks of the lifecycle (contract 12.6 and 13): a project's retention settings and its deletion
//! requests.
//!
//! - A retention change is one transaction that compares the project's version, raises the project's floors
//!   to what the old settings had hidden, and writes the new settings with a higher `config_version`. The
//!   accepting node's snapshot follows before the call returns, so its reads hide expired rows at once.
//! - A deletion request is a Postgres row and a `Tombstone` frame in the accepting node's WAL: the call
//!   returns only after the frame is durable (contract 4.5), with the request already in the node's
//!   pending-deletion set (contract 13.3, step 1).

use std::sync::Arc;

use crucible_auth::stored_project_scope;
use crucible_control::{
    ControlStore, DeletionRequest, DeletionSelector, LIVE_WITHIN, MAX_DELETION_TRACES, Node,
    Project, RECENT_WITHIN, RetentionFloor, TxError, transaction,
};
use crucible_env::Env;
use crucible_plan::RetentionFloors;
use crucible_records::{DeletionRequestId, DeletionState, ProjectId, ProjectScope, Timestamp};
use crucible_schema::{RetentionBinding, RetentionSettings, retention_cutoff};

use crate::deletion::{EARLIER_DELETION_BY, earlier_deletion_id, held};
use crate::node::{AckError, LogError, NodeState};
use crate::retention::{floors, settings};
use crate::sweep::listed;

/// The longest retention a project can set, in days.
pub const MAX_RETENTION_DAYS: u32 = 36_500;
/// The longest `user_id`, `issuer` or `session_id` a deletion names, in bytes.
pub const MAX_SELECTOR_BYTES: usize = 512;
/// The most deletion requests one list page holds.
pub const MAX_DELETION_PAGE: u32 = 100;
/// How far ahead of this node's clock another node's may be when it hides rows by retention: the floor of a
/// retention change is taken this far ahead, so that it covers what any node had hidden.
const CLOCK_SKEW_MICROS: i64 = 600_000_000;
/// How often a transaction that lost a write race is run again.
const RETRIES: u32 = 3;

/// A project's retention as the API shows it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Retention {
    /// The settings.
    pub settings: RetentionSettings,
    /// What earlier settings had hidden and stays hidden.
    pub floors: RetentionFloors,
    /// The project's version, for `If-Match`.
    pub version: u64,
}

/// A deletion request to create.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct NewDeletion {
    /// What to delete.
    pub selector: DeletionSelector,
    /// Who asks: `user:<id>` or `key:<id>`.
    pub requested_by: String,
    /// The `Idempotency-Key` and the hash of the request body under it.
    pub idempotency: Option<(String, String)>,
}

/// An accepted deletion request.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Accepted {
    /// The request row.
    pub request: DeletionRequest,
    /// Whether the row was made by an earlier call under the same idempotency key.
    pub replayed: bool,
}

/// Why the lifecycle refused or failed a call.
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
pub enum ServiceError {
    /// A value is not acceptable; `reason` says what to send instead.
    #[error("{field}: {reason}")]
    Invalid {
        /// The member of the request body.
        field: &'static str,
        /// What is wrong and what is accepted.
        reason: String,
    },
    /// The project changed since the caller read it.
    #[error("the project is at version {current}")]
    VersionMismatch {
        /// The project's version now.
        current: u64,
    },
    /// The project does not exist any more.
    #[error("the project does not exist")]
    NotFound,
    /// The idempotency key was used for another request.
    #[error("the idempotency key was used for another request")]
    KeyReused,
    /// The request row exists and its tombstone is not durable on this node yet. The node's timer appends it
    /// within seconds; the caller may also send the request again under the same idempotency key.
    #[error(transparent)]
    Log(#[from] LogError),
    /// The control store failed.
    #[error(transparent)]
    Store(#[from] TxError),
}

/// The lifecycle of one node, for the API.
#[derive(Clone, Debug)]
pub struct Service {
    env: Env,
    control: Arc<dyn ControlStore>,
    node: Arc<NodeState>,
}

fn invalid(field: &'static str, reason: impl Into<String>) -> ServiceError {
    ServiceError::Invalid {
        field,
        reason: reason.into(),
    }
}

/// Checks retention settings (contract 13.1): each is 1 to 36,500 days or unset, and the payload and
/// MCP-content settings are at most `retention_days`.
pub fn check_retention(new: &RetentionSettings) -> Result<(), ServiceError> {
    let fields = [
        ("retention_days", new.retention_days),
        ("payload_retention_days", new.payload_retention_days),
        ("mcp_content_retention_days", new.mcp_content_retention_days),
    ];
    for (field, days) in fields {
        if days.is_some_and(|days| !(1..=MAX_RETENTION_DAYS).contains(&days)) {
            return Err(invalid(
                field,
                format!("send 1 to {MAX_RETENTION_DAYS} days, or null to keep the data forever"),
            ));
        }
    }
    for (field, days) in &fields[1..] {
        if let (Some(days), Some(all)) = (days, new.retention_days)
            && *days > all
        {
            return Err(invalid(
                field,
                format!("at most retention_days ({all}); raise retention_days or lower this value"),
            ));
        }
    }
    Ok(())
}

/// Checks a deletion selector (contract 13.3) and returns it in canonical form: trace ids sorted and unique.
pub fn check_selector(selector: DeletionSelector) -> Result<DeletionSelector, ServiceError> {
    let text = |field: &'static str, value: &str| {
        if value.is_empty() || value.len() > MAX_SELECTOR_BYTES {
            Err(invalid(
                field,
                format!("send 1 to {MAX_SELECTOR_BYTES} bytes"),
            ))
        } else {
            Ok(())
        }
    };
    match selector {
        DeletionSelector::Traces(mut ids) => {
            ids.sort_unstable();
            ids.dedup();
            if ids.is_empty() || ids.len() > MAX_DELETION_TRACES {
                return Err(invalid(
                    "trace_ids",
                    format!(
                        "send 1 to {MAX_DELETION_TRACES} trace ids; split a longer list into several requests"
                    ),
                ));
            }
            if ids.iter().any(|id| id.is_zero()) {
                return Err(invalid("trace_ids", "the all-zero trace id names no trace"));
            }
            Ok(DeletionSelector::Traces(ids))
        }
        DeletionSelector::User { user_id, issuer } => {
            text("user_id", &user_id)?;
            if let Some(issuer) = &issuer {
                text("issuer", issuer)?;
            }
            Ok(DeletionSelector::User { user_id, issuer })
        }
        DeletionSelector::Session(session_id) => {
            text("session_id", &session_id)?;
            Ok(DeletionSelector::Session(session_id))
        }
        DeletionSelector::Project => Err(invalid(
            "kind",
            "a whole project is deleted with the project: an org owner or admin sends DELETE \
             /api/v1/projects/{project_id}, which also removes its data",
        )),
    }
}

/// What the settings had hidden at `now`, per setting.
fn hidden(old: &RetentionSettings, now: Timestamp) -> RetentionFloor {
    let cutoff = |binding| {
        old.days(binding)
            .and_then(|days| retention_cutoff(now, days).ok())
            .map(|day| day.start())
    };
    RetentionFloor {
        retention: cutoff(RetentionBinding::RetentionDays),
        payload: cutoff(RetentionBinding::PayloadRetentionDays),
        mcp_content: cutoff(RetentionBinding::McpContentRetentionDays),
    }
}

fn live(project: Option<Project>) -> Result<Project, ServiceError> {
    project
        .filter(|project| project.deleted_at.is_none())
        .ok_or(ServiceError::NotFound)
}

impl Service {
    /// The lifecycle of the node `node` over the control store.
    pub fn new(env: &Env, control: Arc<dyn ControlStore>, node: Arc<NodeState>) -> Self {
        Self {
            env: env.clone(),
            control,
            node,
        }
    }

    /// The node this service runs on.
    pub fn node(&self) -> &Arc<NodeState> {
        &self.node
    }

    async fn floor_of(&self, project_id: ProjectId) -> Result<RetentionFloor, TxError> {
        Ok(self
            .control
            .lifecycle()
            .floors()
            .await?
            .into_iter()
            .find(|(id, _)| *id == project_id)
            .map_or_else(RetentionFloor::default, |(_, floor)| floor))
    }

    /// A project's retention.
    pub async fn retention(&self, scope: ProjectScope) -> Result<Retention, ServiceError> {
        let project_id = scope.project_id();
        let project = live(self.control.projects().get(project_id).await?)?;
        Ok(Retention {
            settings: settings(&project),
            floors: floors(self.floor_of(project_id).await?),
            version: project.version,
        })
    }

    /// Replaces a project's retention settings if the project is at version `expected`. Shortening applies to
    /// existing data at once; lengthening never shows what was already hidden (contract 13.1).
    pub async fn set_retention(
        &self,
        scope: ProjectScope,
        expected: u64,
        new: RetentionSettings,
    ) -> Result<Retention, ServiceError> {
        check_retention(&new)?;
        let project_id = scope.project_id();
        let now = self
            .env
            .clock
            .wall_now()
            .saturating_add_micros(CLOCK_SKEW_MICROS);
        let mut attempt = 0;
        let written = loop {
            attempt += 1;
            let result = transaction(self.control.as_ref(), |tx| {
                Box::pin(async move {
                    let project = match live(tx.projects().get(project_id).await?) {
                        Ok(project) => project,
                        Err(refusal) => return Ok(Err(refusal)),
                    };
                    if project.version != expected {
                        return Ok(Err(ServiceError::VersionMismatch {
                            current: project.version,
                        }));
                    }
                    tx.lifecycle()
                        .raise_floor(project_id, hidden(&settings(&project), now))
                        .await?;
                    let next = Project {
                        retention_days: new.retention_days,
                        payload_retention_days: new.payload_retention_days,
                        mcp_content_retention_days: new.mcp_content_retention_days,
                        config_version: project.config_version + 1,
                        ..project
                    };
                    if !tx.projects().update_if_version(&next, expected).await? {
                        return Ok(Err(ServiceError::VersionMismatch { current: expected }));
                    }
                    Ok(Ok(()))
                })
            })
            .await;
            match result {
                Err(TxError::SerializationFailure) if attempt < RETRIES => {}
                other => break other,
            }
        };
        match written {
            Ok(Ok(())) => {}
            Ok(Err(refusal)) => return Err(refusal),
            // The commit may have been applied: what is stored decides.
            Err(TxError::CommitUnknown) => {
                let now = self.retention(scope).await?;
                if now.settings != new || now.version != expected + 1 {
                    return Err(ServiceError::Store(TxError::CommitUnknown));
                }
            }
            Err(error) => return Err(error.into()),
        }
        let floor = floors(self.floor_of(project_id).await?);
        self.node.retention().set(project_id, new, floor);
        Ok(Retention {
            settings: new,
            floors: floor,
            version: expected + 1,
        })
    }

    /// Records this node's tombstone for a request that reads must already honour.
    async fn log(&self, request: &DeletionRequest) -> Result<(), ServiceError> {
        self.node.pending().add(request);
        match self.node.acknowledge(self.control.as_ref(), request).await {
            // The tombstone is durable; the node's timer records the acknowledgement that Postgres did not
            // take.
            Ok(()) | Err(AckError::Store(_)) => Ok(()),
            Err(AckError::Log(error)) => Err(error.into()),
        }
    }

    async fn replay(
        &self,
        existing: DeletionRequest,
        hash: &str,
    ) -> Result<Accepted, ServiceError> {
        if existing.request_hash != hash {
            return Err(ServiceError::KeyReused);
        }
        if matches!(
            existing.state,
            DeletionState::Pending | DeletionState::Logged
        ) {
            let acks = self.control.lifecycle().acks(existing.id).await?;
            if !acks.iter().any(|ack| ack.wal_epoch == self.node.epoch()) {
                self.log(&existing).await?;
            }
        }
        Ok(Accepted {
            request: existing,
            replayed: true,
        })
    }

    /// Creates a deletion request (contract 13.3, step 1) and makes its tombstone durable on this node.
    pub async fn request_deletion(
        &self,
        scope: ProjectScope,
        new: NewDeletion,
    ) -> Result<Accepted, ServiceError> {
        let project_id = scope.project_id();
        let selector = check_selector(new.selector)?;
        let repo = self.control.lifecycle();
        let (key, hash) = match &new.idempotency {
            Some((key, hash)) => (Some(key.as_str()), hash.as_str()),
            None => (None, ""),
        };
        if let Some(key) = key
            && let Some(existing) = repo
                .request_by_key(project_id, &new.requested_by, key)
                .await?
        {
            return self.replay(existing, hash).await;
        }
        let now = self.env.clock.wall_now();
        let mut request = DeletionRequest {
            id: DeletionRequestId::from_uuid(self.env.new_id()),
            project_id,
            selector,
            state: DeletionState::Pending,
            requested_at: now,
            deletion_seq: 0,
            requested_by: new.requested_by.clone(),
            idempotency_key: key.map(str::to_owned),
            request_hash: hash.to_owned(),
            places: "{}".to_owned(),
            attempts: 0,
            error: None,
            updated_at: now,
        };
        match repo.insert_request(&request).await {
            Ok(seq) => request.deletion_seq = seq,
            Err(TxError::UniqueViolation(constraint))
                if constraint == "deletion_requests_idempotency_key" =>
            {
                // Another call under the same key won the race.
                let existing = match key {
                    Some(key) => {
                        repo.request_by_key(project_id, &new.requested_by, key)
                            .await?
                    }
                    None => None,
                };
                return match existing {
                    Some(existing) => self.replay(existing, hash).await,
                    None => Err(ServiceError::KeyReused),
                };
            }
            Err(TxError::ForeignKeyViolation(_)) => return Err(ServiceError::NotFound),
            Err(TxError::CommitUnknown) => {
                // The row may be there: what is stored decides.
                match repo.request(project_id, request.id).await? {
                    Some(stored) => request = stored,
                    None => return Err(ServiceError::Store(TxError::CommitUnknown)),
                }
            }
            Err(error) => return Err(error.into()),
        }
        self.log(&request).await?;
        Ok(Accepted {
            request,
            replayed: false,
        })
    }

    /// The scope of a deleted project, under which its deletion requests stay readable: among them the purge
    /// that deleting the project started (contract 13.4). `None` for a project that exists and is not deleted,
    /// or that does not exist.
    pub async fn deleted_scope(
        &self,
        project_id: ProjectId,
    ) -> Result<Option<ProjectScope>, ServiceError> {
        Ok(self
            .control
            .projects()
            .get(project_id)
            .await?
            .filter(|project| project.deleted_at.is_some())
            .and_then(|project| stored_project_scope(&project).ok()))
    }

    /// One deletion request of a project, the held project deletion request of a deleted project among them
    /// ([`Service::deletions`]), with what a pending request waits for ([`Service::unrecorded`]).
    pub async fn deletion(
        &self,
        scope: ProjectScope,
        id: DeletionRequestId,
    ) -> Result<Option<DeletionRequest>, ServiceError> {
        let project_id = scope.project_id();
        let repo = self.control.lifecycle();
        if let Some(found) = repo.request(project_id, id).await? {
            let mut found = [found];
            self.unrecorded(&mut found).await?;
            let [found] = found;
            return Ok(Some(found));
        }
        if id != earlier_deletion_id(project_id) {
            return Ok(None);
        }
        let newest = repo.list_requests(project_id, None, 1).await?;
        self.held_purge(project_id, &newest).await
    }

    /// The deletion requests of a project with a sequence number below `before`, newest first. While a node that
    /// cannot read a project deletion request runs or reported within a day, a deleted project has none (contract
    /// 13.4); its first page then starts with that request in the form the leader makes it later, pending, with what
    /// it waits for as its error. A pending request that a running server of 0.1.4 or earlier has not recorded says so
    /// ([`Service::unrecorded`]).
    pub async fn deletions(
        &self,
        scope: ProjectScope,
        before: Option<u64>,
        limit: u32,
    ) -> Result<Vec<DeletionRequest>, ServiceError> {
        let project_id = scope.project_id();
        let mut listed = self
            .control
            .lifecycle()
            .list_requests(project_id, before, limit.clamp(1, MAX_DELETION_PAGE))
            .await?;
        self.unrecorded(&mut listed).await?;
        if before.is_none()
            && let Some(held) = self.held_purge(project_id, &listed).await?
        {
            listed.insert(0, held);
        }
        Ok(listed)
    }

    /// The project deletion request of a deleted project that has none because a node that cannot read one runs or
    /// reported within [`RECENT_WITHIN`] ([`held`]), in the form the server that holds the `lifecycle` lease makes it
    /// once none does, with why it waits as its error. `newest` is the project's newest requests: a project deletion
    /// request, once made, is the newest, since a deleted project takes no other request.
    async fn held_purge(
        &self,
        project_id: ProjectId,
        newest: &[DeletionRequest],
    ) -> Result<Option<DeletionRequest>, ServiceError> {
        if newest
            .iter()
            .any(|request| request.selector == DeletionSelector::Project)
        {
            return Ok(None);
        }
        let Some(deleted_at) = self
            .control
            .projects()
            .get(project_id)
            .await?
            .and_then(|project| project.deleted_at)
        else {
            return Ok(None);
        };
        let recent = self.control.lifecycle().live_nodes(RECENT_WITHIN).await?;
        let db_now = self.control.db_now().await?;
        Ok(held(&recent, db_now).map(|why| DeletionRequest {
            error: Some(why),
            ..DeletionRequest::project(
                earlier_deletion_id(project_id),
                project_id,
                deleted_at,
                EARLIER_DELETION_BY.to_owned(),
            )
        }))
    }

    /// Sets, at read time and without storing it, the error of each of `listed` that is pending with none of its own
    /// while a running server of 0.1.4 or earlier has not recorded it and the deployment holds a project deletion
    /// request (contract 13.4). Such a server reads no deletion request once one of kind `project` exists, so it
    /// records none, and the request waits for it until it is upgraded or stopped.
    async fn unrecorded(&self, listed: &mut [DeletionRequest]) -> Result<(), ServiceError> {
        let waiting = |request: &DeletionRequest| {
            request.state == DeletionState::Pending && request.error.is_none()
        };
        if !listed.iter().any(waiting) {
            return Ok(());
        }
        let repo = self.control.lifecycle();
        let earlier: Vec<Node> = repo
            .live_nodes(LIVE_WITHIN)
            .await?
            .into_iter()
            .filter(|node| !node.reads_project_requests())
            .collect();
        if earlier.is_empty() || repo.project_requests().await?.is_empty() {
            return Ok(());
        }
        for request in listed.iter_mut().filter(|request| waiting(request)) {
            let acks = repo.acks(request.id).await?;
            let unacked: Vec<&Node> = earlier
                .iter()
                .filter(|node| !acks.iter().any(|ack| ack.wal_epoch == node.wal_epoch))
                .collect();
            if !unacked.is_empty() {
                request.error = Some(unrecorded_by(&unacked));
            }
        }
        Ok(())
    }
}

/// What a pending request waits for while the running servers `unacked` of 0.1.4 or earlier have not recorded it
/// ([`Service::unrecorded`]): each by its WAL epoch and version, and what to do.
fn unrecorded_by(unacked: &[&Node]) -> String {
    let named: Vec<String> = unacked
        .iter()
        .map(|node| {
            format!(
                "the server with WAL epoch {} ({})",
                node.wal_epoch, node.version
            )
        })
        .collect();
    let pronoun = if named.len() > 1 { "them" } else { "it" };
    format!(
        "waits for {} to record it, and a server of 0.1.4 or earlier cannot read deletion requests once a project \
         deletion request exists: upgrade or stop {pronoun}, and the request goes on within about 90 seconds",
        listed(&named)
    )
}

#[cfg(test)]
mod tests {
    use crucible_records::TraceId;

    use super::*;

    fn days(retention: Option<u32>, payload: Option<u32>, mcp: Option<u32>) -> RetentionSettings {
        RetentionSettings {
            retention_days: retention,
            payload_retention_days: payload,
            mcp_content_retention_days: mcp,
        }
    }

    fn field(result: Result<(), ServiceError>) -> Option<&'static str> {
        match result {
            Err(ServiceError::Invalid { field, .. }) => Some(field),
            _ => None,
        }
    }

    #[test]
    fn retention_settings_are_bounded_and_capped_by_retention_days() {
        assert_eq!(check_retention(&days(None, None, None)), Ok(()));
        assert_eq!(check_retention(&days(Some(30), Some(30), Some(1))), Ok(()));
        assert_eq!(check_retention(&days(None, Some(7), Some(7))), Ok(()));
        assert_eq!(
            field(check_retention(&days(Some(0), None, None))),
            Some("retention_days")
        );
        assert_eq!(
            field(check_retention(&days(
                Some(MAX_RETENTION_DAYS + 1),
                None,
                None
            ))),
            Some("retention_days")
        );
        assert_eq!(
            field(check_retention(&days(Some(30), Some(31), None))),
            Some("payload_retention_days")
        );
        assert_eq!(
            field(check_retention(&days(Some(30), None, Some(31)))),
            Some("mcp_content_retention_days")
        );
        let refusal = check_retention(&days(Some(30), Some(31), None)).unwrap_err();
        assert_eq!(
            refusal.to_string(),
            "payload_retention_days: at most retention_days (30); raise retention_days or lower this value"
        );
    }

    #[test]
    fn selectors_are_checked_and_trace_ids_made_canonical() {
        let trace = |n: u8| TraceId::from_bytes([n; 16]);
        assert_eq!(
            check_selector(DeletionSelector::Traces(vec![trace(2), trace(1), trace(2)])),
            Ok(DeletionSelector::Traces(vec![trace(1), trace(2)]))
        );
        assert!(check_selector(DeletionSelector::Traces(Vec::new())).is_err());
        assert!(check_selector(DeletionSelector::Traces(vec![TraceId::ZERO])).is_err());
        let many: Vec<TraceId> = (0..=MAX_DELETION_TRACES as u32)
            .map(|n| {
                let mut bytes = [1; 16];
                bytes[..4].copy_from_slice(&n.to_be_bytes());
                TraceId::from_bytes(bytes)
            })
            .collect();
        assert!(check_selector(DeletionSelector::Traces(many)).is_err());
        let user = |user_id: &str, issuer: Option<&str>| DeletionSelector::User {
            user_id: user_id.to_owned(),
            issuer: issuer.map(str::to_owned),
        };
        assert!(check_selector(user("ada", Some("https://issuer.example"))).is_ok());
        assert!(check_selector(user("", None)).is_err());
        assert!(check_selector(user("ada", Some(""))).is_err());
        assert!(check_selector(DeletionSelector::Session("x".repeat(513))).is_err());
        assert!(check_selector(DeletionSelector::Session("s-1".to_owned())).is_ok());
        // A whole project is deleted with the project, and the refusal says so.
        let Err(ServiceError::Invalid { field, reason }) =
            check_selector(DeletionSelector::Project)
        else {
            panic!("a project deletion request was accepted");
        };
        assert_eq!(field, "kind");
        assert!(
            reason.contains("DELETE /api/v1/projects/{project_id}"),
            "{reason}"
        );
    }

    /// Contract 13.4: a pending request that running servers of 0.1.4 or earlier have not recorded names each of them
    /// and says to upgrade or stop it, or them.
    #[test]
    fn a_pending_request_names_each_earlier_server_that_has_not_recorded_it() {
        let node = |n: u8, version: &str| Node {
            wal_epoch: crucible_records::WalEpoch::from_bytes([n; 16]),
            heartbeat_at: Timestamp::EPOCH,
            version: version.to_owned(),
            checkpoint_lsn: crucible_records::Lsn::ZERO,
            address: String::new(),
            node_clock: None,
        };
        let (one, two, three) = (node(1, "0.1.4"), node(2, "0.1.3"), node(3, "0.1.4"));
        let epoch = |node: &Node| node.wal_epoch.to_string();
        assert_eq!(
            unrecorded_by(&[&one]),
            format!(
                "waits for the server with WAL epoch {} (0.1.4) to record it, and a server of 0.1.4 or earlier \
                 cannot read deletion requests once a project deletion request exists: upgrade or stop it, and the \
                 request goes on within about 90 seconds",
                epoch(&one)
            )
        );
        let both = unrecorded_by(&[&one, &two]);
        assert!(
            both.starts_with(&format!(
                "waits for the server with WAL epoch {} (0.1.4) and the server with WAL epoch {} (0.1.3) to record it",
                epoch(&one),
                epoch(&two)
            )),
            "{both}"
        );
        assert!(both.contains("upgrade or stop them,"), "{both}");
        let all = unrecorded_by(&[&one, &two, &three]);
        assert!(
            all.contains(&format!(
                "WAL epoch {} (0.1.4), the server with WAL epoch {} (0.1.3) and the server with WAL epoch {} (0.1.4) \
                 to record it",
                epoch(&one),
                epoch(&two),
                epoch(&three)
            )),
            "{all}"
        );
    }

    #[test]
    fn the_floor_of_a_change_is_what_the_old_settings_had_hidden() {
        let day = 86_400_000_000;
        let now = Timestamp::from_micros(100 * day + 5);
        let floor = hidden(&days(Some(30), Some(7), None), now);
        assert_eq!(floor.retention, Some(Timestamp::from_micros(70 * day)));
        assert_eq!(floor.payload, Some(Timestamp::from_micros(93 * day)));
        // The MCP-content setting was unset, so `retention_days` bound it.
        assert_eq!(floor.mcp_content, Some(Timestamp::from_micros(70 * day)));
        assert_eq!(
            hidden(&days(None, None, None), now),
            RetentionFloor::default()
        );
    }
}
