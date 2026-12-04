//! The Postgres side of the binary: the control store from the configuration, and the migrations ledger of
//! contract 6.6.
//!
//! With Postgres configured, `crucible migrate` and `serve --migrate` apply the Postgres migrations and then
//! the ClickHouse schema and access steps that the ledger (`schema_migrations`) does not hold yet, or holds with
//! other content. The ClickHouse steps run under the `migrations` lease (contract 11.7), renewed every 5 s while a
//! step applies, and each is recorded with the checksum of what was applied in a transaction fenced by the lease's
//! token, so two nodes that migrate at once never interleave, even over a step that runs longer than the lease
//! lives, and a step whose content changed applies once. A server started without `--migrate` waits until the
//! ledger records every step ([`ensure_migrated`]). Without Postgres there is no ledger and every step is applied
//! each time, which their idempotence allows ([`apply_without_ledger`]).
//!
//! A replica added to the cluster later, or rebuilt empty, lacks the objects that the recorded steps created on the
//! others: under the same lease, and before any step, the migration creates them on it from this version's steps,
//! without a data statement ([`ApplyStep::repair`]). The ledger stays as it was.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use crucible_control::{
    ControlStore, LEASE_RENEW_EVERY, LEASE_SAFETY_MARGIN, LEASE_TTL, Lease, LeaseName, LedgerEntry,
    MigrationKind, TxError,
};
use crucible_control_pg::{PgConfig, PgControlStore};
use crucible_env::{ClockExt as _, Env, Instant};
use crucible_schema::{ACCESS_SERVICE, LEDGER_ORDER, MigrationStep, StepKind, without_secrets};
use sha2::{Digest, Sha256};

/// How long a migration waits for another node's `migrations` lease before it gives up.
const LEASE_WAIT: Duration = Duration::from_secs(60);
/// The pause between attempts to take the lease, and between attempts to record a step.
const RETRY_EVERY: Duration = Duration::from_secs(1);
/// How often recording a step is tried again after a retryable failure.
const RECORD_ATTEMPTS: u32 = 5;

/// A step being applied.
pub(crate) type Applying<'a> = Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send + 'a>>;

/// Why the service identities refuse this node's master key, or `None` when they accept it.
pub(crate) type Refusal<'a> = Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>>;

/// Why the migrations ledger does not fit this ClickHouse, or `None` when it does.
pub(crate) type Misfit<'a> =
    Pin<Box<dyn Future<Output = anyhow::Result<Option<String>>> + Send + 'a>>;

/// Which replicas lack Crucible's objects that another replica holds, or `None` when none does.
pub(crate) type Incomplete<'a> =
    Pin<Box<dyn Future<Output = anyhow::Result<Option<String>>> + Send + 'a>>;

/// A repair of the replicas that lack Crucible's objects.
pub(crate) type Repairing<'a> = Pin<Box<dyn Future<Output = anyhow::Result<Repaired>> + Send + 'a>>;

/// What a repair of the replicas that lacked Crucible's objects did.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct Repaired {
    /// The replicas it created the objects on.
    pub(crate) replicas: Vec<String>,
    /// The registrations it dropped first: each the replica and the table.
    pub(crate) dropped: Vec<(String, String)>,
    /// The replicas it created nothing on, when it waits.
    pub(crate) unrepaired: Option<Unrepaired>,
}

/// Replicas that lack Crucible's tables, users or row policies, and whose repair waits: for a replica that is down,
/// or for the master key the deployment was migrated with.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Unrepaired {
    /// Which replicas, what they lack, why the repair waits and what to do.
    pub(crate) reason: String,
    /// Whether the replica that `clickhouse.url` names is one of them.
    pub(crate) local: bool,
}

impl std::fmt::Display for Unrepaired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

/// What a migration left for a later one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Unfinished {
    /// Changed steps wait for the master key the deployment was migrated with.
    Deferred(Deferred),
    /// The repair of replicas that lack Crucible's objects waits.
    Unrepaired(Unrepaired),
}

impl std::fmt::Display for Unfinished {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Deferred(deferred) => deferred.fmt(f),
            Self::Unrepaired(unrepaired) => unrepaired.fmt(f),
        }
    }
}

/// What applies a step to ClickHouse.
pub(crate) trait ApplyStep: Sync {
    /// Applies the step. It is idempotent, so a step that failed part-way is applied again.
    fn apply<'a>(&'a self, step: &'a MigrationStep) -> Applying<'a>;

    /// Why the service identities refuse this node's master key, or `None` when they accept it. A step that the
    /// ledger records with other content applies again only under a key they accept: a start with another master
    /// key applies nothing that a start with the right key recorded (contract 6.6).
    fn refusal(&self) -> Refusal<'_>;

    /// Why a ledger that records access step A1 does not fit this ClickHouse: it holds none of the service users that
    /// A1 creates, so the steps the ledger records were applied to another ClickHouse, such as a single-server
    /// deployment's when a new cluster was given its Postgres. `None` when it holds any of them; then a refused key is
    /// a wrong master key (contract 1.7).
    fn without_service_users(&self) -> Misfit<'_>;

    /// Which replicas in the cluster lack Crucible's tables, users or row policies that another replica holds, as a
    /// phrase that names each and what it lacks; `None` when none does, as on a single server.
    fn incomplete(&self) -> Incomplete<'_>;

    /// Creates Crucible's objects on those replicas from the statements of `steps` that build each replica's objects,
    /// and runs no data statement (contract 6.6).
    fn repair<'a>(&'a self, steps: &'a [MigrationStep]) -> Repairing<'a>;
}

/// The steps that changed since the ledger recorded them and were not applied again, because the service identities
/// refuse this node's master key. They apply at the next migration with the key the deployment was migrated with.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Deferred {
    /// The steps, in order.
    pub(crate) steps: Vec<&'static str>,
    /// Why the service identities refuse the key.
    pub(crate) reason: String,
}

impl std::fmt::Display for Deferred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (noun, them, they) = if self.steps.len() == 1 {
            ("step", "it", "it is")
        } else {
            ("steps", "them", "they are")
        };
        write!(
            f,
            "ClickHouse migration {noun} {} changed since the migrations ledger recorded {them}, and the service \
             identities refuse this server's master key ({}), so {they} not applied. Run `crucible migrate` again \
             with the master key this deployment was migrated with (master_key_file, --master-key-file or \
             CRUCIBLE_MASTER_KEY); the other steps are applied",
            self.steps.join(", "),
            self.reason
        )
    }
}

/// The control plane of this node.
#[derive(Clone, Debug)]
pub(crate) struct Control {
    config: PgConfig,
    pub(crate) store: PgControlStore,
    /// One Postgres migration at a time on this node: `serve --migrate` starts them for the identity tasks and
    /// again before the ClickHouse steps, and two at once would race on the same tables.
    migrating: Arc<tokio::sync::Mutex<()>>,
}

impl Control {
    /// The store over `env`. No connection is opened yet.
    pub(crate) fn new(env: &Env, config: &crucible_config::Postgres) -> anyhow::Result<Self> {
        let config = PgConfig {
            password: config
                .password
                .as_ref()
                .map(|password| password.expose().to_owned()),
            main_pool: config.pool_size,
            ..PgConfig::new(config.url.expose())
        };
        let store = PgControlStore::new(env, &config).context("the Postgres configuration")?;
        Ok(Self {
            config,
            store,
            migrating: Arc::default(),
        })
    }

    /// The store, as the API's dashboard routes hold it.
    pub(crate) fn dashboards(&self) -> Arc<dyn crucible_control::ControlStore> {
        Arc::new(self.store.clone())
    }

    /// Applies the Postgres migrations, then the steps of `steps` that the ledger does not hold, or the repair of the
    /// replicas that lack Crucible's objects. Answers the changed steps that wait for another master key, or a repair
    /// that waits.
    pub(crate) async fn migrate(
        &self,
        env: &Env,
        steps: &[MigrationStep],
        apply: &dyn ApplyStep,
    ) -> anyhow::Result<Option<Unfinished>> {
        self.migrate_postgres(env).await?;
        let holder = format!("migrate-{}", env.new_id());
        apply_steps(env, &self.store, &holder, steps, apply).await
    }

    /// Applies the Postgres migrations and records them in the ledger.
    pub(crate) async fn migrate_postgres(&self, env: &Env) -> anyhow::Result<()> {
        let _one_at_a_time = self.migrating.lock().await;
        let applied = crucible_control_pg::migrate(env, &self.config)
            .await
            .context("applying the Postgres migrations")?;
        for entry in &applied {
            tracing::info!(step = entry.id, "postgres migration applied");
        }
        Ok(())
    }
}

/// The ledger checksum of a step: SHA-256 over its statements with the password digests left out. The digests are
/// derived from the master key, so a start with another key finds every step a start with the right key recorded
/// and applies none of them again (contract 6.6).
pub(crate) fn checksum(step: &MigrationStep) -> String {
    digest(step.statements.iter().map(|s| without_secrets(s)))
}

/// The checksum that ledger rows written before the digests were left out hold: over the whole statements. Such a
/// row still matches under the master key it was recorded with.
fn checksum_with_digests(step: &MigrationStep) -> String {
    digest(step.statements.iter().map(|s| Cow::Borrowed(s.as_str())))
}

fn digest<'a>(statements: impl Iterator<Item = Cow<'a, str>>) -> String {
    let mut hasher = Sha256::new();
    for statement in statements {
        hasher.update(
            u64::try_from(statement.len())
                .unwrap_or(u64::MAX)
                .to_le_bytes(),
        );
        hasher.update(statement.as_bytes());
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Takes the `migrations` lease, waiting while another node holds it.
async fn acquire(env: &Env, store: &dyn ControlStore, holder: &str) -> anyhow::Result<Lease> {
    let deadline = env.clock.now().saturating_add(LEASE_WAIT);
    loop {
        let attempt = store
            .leases()
            .acquire(LeaseName::Migrations, holder, LEASE_TTL)
            .await;
        match attempt {
            Ok(Some(lease)) => return Ok(lease),
            Ok(None) if env.clock.now() < deadline => {}
            Ok(None) => anyhow::bail!(
                "another node has held the migrations lease for {} s; it is still migrating. Run the \
                 migration again when it has finished",
                LEASE_WAIT.as_secs()
            ),
            // The lease may have been taken for this holder; it expires by itself.
            Err(error) if error.is_retryable() || error == TxError::CommitUnknown => {
                anyhow::ensure!(
                    env.clock.now() < deadline,
                    "taking the migrations lease: {error}"
                );
            }
            Err(error) => return Err(error).context("taking the migrations lease"),
        }
        env.clock.sleep(RETRY_EVERY).await;
    }
}

/// Records `entry` in a transaction fenced by `lease`.
async fn record(
    env: &Env,
    store: &dyn ControlStore,
    lease: &Lease,
    entry: &LedgerEntry,
) -> anyhow::Result<()> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let result = async {
            let tx = store.begin().await?;
            tx.fence(lease).await?;
            tx.migrations().apply(entry).await?;
            tx.commit().await
        }
        .await;
        let error = match result {
            Ok(()) => return Ok(()),
            Err(TxError::Fenced) => anyhow::bail!(
                "the migrations lease was lost while step {} ran, so it is not recorded. Run the migration \
                 again: the step is idempotent",
                entry.id
            ),
            Err(error) => error,
        };
        // An unknown commit is settled by reading the ledger back.
        if error == TxError::CommitUnknown
            && let Ok(applied) = store.migrations().applied().await
            && applied
                .iter()
                .any(|row| row.id == entry.id && row.checksum == entry.checksum)
        {
            return Ok(());
        }
        let retry = error.is_retryable() || error == TxError::CommitUnknown;
        if !retry || attempt >= RECORD_ATTEMPTS {
            return Err(error)
                .with_context(|| format!("recording step {} in the ledger", entry.id));
        }
        env.clock.sleep(RETRY_EVERY).await;
    }
}

/// Renews `lease` before a step or a repair, which then holds it from now on.
async fn renewed(store: &dyn ControlStore, lease: &Lease) -> anyhow::Result<Lease> {
    store
        .leases()
        .renew(lease, LEASE_TTL)
        .await
        .context("renewing the migrations lease")?
        .context("the migrations lease was lost; run the migration again")
}

/// Runs `work`, a step or a repair, while renewing `lease` every 5 s (contract 11.7), so that work that runs longer
/// than the lease lives, such as the copy of step 0005, keeps it, and a node that starts meanwhile waits instead of
/// running the same work beside it. `asked` is when the last renewal was sent. The work ends with `lost()` when the
/// lease is lost: Postgres says so, or the lease's local window ends before a renewal got through. ClickHouse may
/// still finish the statement in flight; the work is idempotent, so the next run does it again.
async fn holding<T>(
    env: &Env,
    store: &dyn ControlStore,
    lease: &mut Lease,
    mut asked: Instant,
    lost: impl Fn() -> anyhow::Error,
    work: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    let window = LEASE_TTL.saturating_sub(LEASE_SAFETY_MARGIN);
    let mut next = asked.saturating_add(LEASE_RENEW_EVERY);
    let mut work = std::pin::pin!(work);
    loop {
        tokio::select! {
            biased;
            done = &mut work => return done,
            () = env.clock.sleep_until(next) => {}
        }
        let until = asked.saturating_add(window);
        let sent = env.clock.now();
        if sent >= until {
            return Err(lost());
        }
        match env
            .clock
            .timeout_at(until, store.leases().renew(lease, LEASE_TTL))
            .await
        {
            Ok(Ok(Some(renewed))) => {
                *lease = renewed;
                asked = sent;
                next = sent.saturating_add(LEASE_RENEW_EVERY);
            }
            Ok(Ok(None)) | Err(_) => return Err(lost()),
            // Nothing was renewed, or the outcome is unknown: the last renewal still bounds this node.
            Ok(Err(error)) => {
                tracing::debug!(%error, "renewing the migrations lease failed; trying again");
                next = env.clock.now().saturating_add(RETRY_EVERY);
            }
        }
    }
}

/// Whether the ledger records `step` with its current content: the checksum without the password digests, or the
/// one over the whole statements that rows written before them hold.
fn recorded(ledger: &BTreeMap<String, String>, step: &MigrationStep) -> bool {
    ledger
        .get(step.id)
        .is_some_and(|held| *held == checksum(step) || *held == checksum_with_digests(step))
}

/// The refusal of a repair of `lacking` replicas while the ledger does not record `pending`, steps of this version,
/// with their current content (contract 1.7): the repair creates each table as this version's steps leave it, and a
/// step still to apply changes tables that those replicas lack.
fn pending_refusal(lacking: &str, pending: &[&str]) -> String {
    let (steps, they) = if pending.len() == 1 {
        ("step", "it changes")
    } else {
        ("steps", "they change")
    };
    format!(
        "{lacking}, and the migrations ledger in Postgres does not record ClickHouse migration {steps} {} with this \
         version's content, so nothing was changed: {they} tables that the replica lacks. Remove the replica from the \
         cluster in remote_servers on every replica, migrate (crucible migrate, or start one server with --migrate), \
         then add the replica back and migrate again",
        pending.join(", ")
    )
}

/// Logs what a repair dropped and created.
fn log_repair(repaired: &Repaired) {
    for (replica, table) in &repaired.dropped {
        tracing::info!(
            replica = replica.as_str(),
            table = table.as_str(),
            "dropped the registration that a replica rebuilt under the same name left in Keeper, so it can create \
             the table again"
        );
    }
    for replica in &repaired.replicas {
        tracing::info!(
            replica = replica.as_str(),
            "created Crucible's tables, users and row policies on a replica that lacked them; it fetches the existing \
             rows from the other replicas"
        );
    }
}

/// Applies every step without a ledger, as their idempotence allows: the repair of the replicas that lack
/// Crucible's objects first, then each step. Answers a repair that waits, and then applies no step: the steps would
/// create the same objects without the checks the repair waits for, a master key the service identities accept and
/// every replica answering.
pub(crate) async fn apply_without_ledger(
    steps: &[MigrationStep],
    apply: &dyn ApplyStep,
) -> anyhow::Result<Option<Unrepaired>> {
    if apply.incomplete().await?.is_some() {
        let repaired = apply.repair(steps).await?;
        log_repair(&repaired);
        if let Some(unrepaired) = repaired.unrepaired {
            return Ok(Some(unrepaired));
        }
    }
    for step in steps {
        apply.apply(step).await?;
        tracing::info!(step = step.id, "migration step applied");
    }
    Ok(None)
}

/// Refuses unless the ledger records every step of this version (`crucible_schema::LEDGER_ORDER`), and when it
/// records steps that `clickhouse` does not hold ([`ApplyStep::without_service_users`]). A server started without
/// `--migrate` checks it before it takes ingest, so its shipper never writes before another node or `crucible
/// migrate` has applied the steps it writes for, such as the copy of the minute rollup that step 0005 makes before
/// the shipper fills the hourly rollup (contract 6.6).
pub(crate) async fn ensure_migrated(
    store: &dyn ControlStore,
    clickhouse: &dyn ApplyStep,
) -> anyhow::Result<()> {
    let recorded =
        store.migrations().applied().await.context(
            "reading the migrations ledger in Postgres, which `crucible migrate` creates",
        )?;
    if recorded.iter().any(|row| row.id == ACCESS_SERVICE)
        && let Some(reason) = clickhouse.without_service_users().await?
    {
        anyhow::bail!(reason);
    }
    let missing: Vec<&str> = LEDGER_ORDER
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| !recorded.iter().any(|row| row.id == *id))
        .collect();
    anyhow::ensure!(
        missing.is_empty(),
        "this version needs ClickHouse migration {} {}, which the migrations ledger does not record: run \
         `crucible migrate`, or start one server with --migrate",
        if missing.len() == 1 { "step" } else { "steps" },
        missing.join(", ")
    );
    Ok(())
}

/// Applies the steps the ledger does not hold, in order, under the `migrations` lease, and records each with the
/// checksum of what was applied. A step that the ledger holds with other content applies again too, unless the
/// service identities refuse this node's master key ([`ApplyStep::refusal`]); such steps are answered.
///
/// Replicas that lack Crucible's objects which another replica holds ([`ApplyStep::incomplete`]) get them first,
/// under the lease: when the ledger records every step of `steps` with its current content, one repair creates them
/// from those steps and no step applies; a repair that waits is answered. Otherwise the migration refuses before it
/// changes anything, and says how to bring the replica in.
pub(crate) async fn apply_steps(
    env: &Env,
    store: &dyn ControlStore,
    holder: &str,
    steps: &[MigrationStep],
    apply: &dyn ApplyStep,
) -> anyhow::Result<Option<Unfinished>> {
    if steps.is_empty() {
        return Ok(None);
    }
    let mut lease = acquire(env, store, holder).await?;
    let result = async {
        let ledger: BTreeMap<String, String> = store
            .migrations()
            .applied()
            .await
            .context("reading the migrations ledger")?
            .into_iter()
            .map(|entry| (entry.id, entry.checksum))
            .collect();
        // A ledger of another ClickHouse would pass over the steps it records with this content, and take the
        // missing service users for a refused master key when they changed.
        if ledger.contains_key(ACCESS_SERVICE)
            && let Some(reason) = apply.without_service_users().await?
        {
            anyhow::bail!(reason);
        }
        if let Some(lacking) = apply.incomplete().await? {
            let pending: Vec<&str> = steps
                .iter()
                .filter(|step| !recorded(&ledger, step))
                .map(|step| step.id)
                .collect();
            if !pending.is_empty() {
                anyhow::bail!(pending_refusal(&lacking, &pending));
            }
            let asked = env.clock.now();
            lease = renewed(store, &lease).await?;
            let lost = || {
                anyhow::anyhow!(
                    "the migrations lease was lost while the replicas that lack Crucible's tables, users or row \
                     policies were given them. Run the migration again, which creates what is still missing"
                )
            };
            let repaired = holding(env, store, &mut lease, asked, lost, apply.repair(steps)).await?;
            log_repair(&repaired);
            return Ok(repaired.unrepaired.map(Unfinished::Unrepaired));
        }
        // Asked once, and only when a recorded step changed.
        let mut refusal = None;
        let mut deferred = Vec::new();
        for step in steps {
            let checksum = checksum(step);
            match ledger.get(step.id) {
                Some(_) if recorded(&ledger, step) => {
                    tracing::debug!(step = step.id, "migration step already recorded");
                    continue;
                }
                Some(_) => {
                    if refusal.is_none() {
                        refusal = Some(apply.refusal().await);
                    }
                    if let Some(Some(reason)) = &refusal {
                        tracing::warn!(
                            step = step.id,
                            reason,
                            "this step changed since the ledger recorded it, and the service identities refuse \
                             this node's master key, so it is not applied again: it applies at the next start \
                             with the master key this deployment was migrated with"
                        );
                        deferred.push(step.id);
                        continue;
                    }
                    tracing::warn!(
                        step = step.id,
                        "the ledger records this step with other content (for example from an earlier version, \
                         or with another sql.statements_per_hour); applying it again"
                    );
                }
                None => {}
            }
            let asked = env.clock.now();
            lease = renewed(store, &lease).await?;
            let lost = || {
                anyhow::anyhow!(
                    "the migrations lease was lost while step {} ran, so it is not recorded. Run the migration \
                     again: the step is idempotent",
                    step.id
                )
            };
            holding(env, store, &mut lease, asked, lost, apply.apply(step)).await?;
            let entry = LedgerEntry {
                id: step.id.to_owned(),
                kind: match step.kind {
                    StepKind::Schema => MigrationKind::ClickhouseSchema,
                    StepKind::Access => MigrationKind::ClickhouseAccess,
                },
                applied_at: env.clock.wall_now(),
                checksum,
            };
            record(env, store, &lease, &entry).await?;
            tracing::info!(step = step.id, "migration step applied and recorded");
        }
        Ok(match refusal {
            Some(Some(reason)) if !deferred.is_empty() => Some(Unfinished::Deferred(Deferred {
                steps: deferred,
                reason,
            })),
            _ => None,
        })
    }
    .await;
    // Shutdown rule of contract 11.7: a leader releases its lease. A failure here only delays the next
    // migration by the lease's 15 s.
    if let Err(error) = store.leases().release(&lease).await {
        tracing::debug!(%error, "releasing the migrations lease");
    }
    result
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use crucible_control::Repos as _;
    use crucible_schema::SqlProfile;
    use crucible_sim::pg_model::{PgFaults, PgModel};
    use crucible_store_clickhouse::Credentials;

    use super::*;
    use crate::store::{ClickHouse, MasterKey};

    fn step(id: &'static str, kind: StepKind, statement: &str) -> MigrationStep {
        MigrationStep {
            id,
            kind,
            statements: vec![statement.to_owned()],
            settings: &[],
        }
    }

    fn steps() -> [MigrationStep; 2] {
        [
            step("0001_schema_base", StepKind::Schema, "CREATE TABLE a"),
            step("0002_access_service", StepKind::Access, "CREATE USER b"),
        ]
    }

    /// A stand-in for ClickHouse: counts the steps, and can refuse access steps or run past the lease.
    #[derive(Default)]
    struct Fake {
        applied: AtomicUsize,
        /// The ids of the steps applied, in order.
        log: Mutex<Vec<&'static str>>,
        refuse_access: bool,
        /// The service identities refuse this node's master key.
        refuse_key: bool,
        /// ClickHouse holds none of the service users.
        without_users: bool,
        /// Run for three lease lifetimes on this clock while another node tries every second to take the lease.
        outlive: Option<(Arc<dyn crucible_env::Clock>, PgModel)>,
        /// Step the database clock past the lease, let another node take it, and finish at once.
        steal: Option<PgModel>,
        /// Make Postgres unavailable, then run for two lease lifetimes on this clock.
        cut_off: Option<(Arc<dyn crucible_env::Clock>, PgModel)>,
        /// A replica lacks Crucible's objects: what `incomplete` answers.
        incomplete: Option<&'static str>,
        /// Each repair: how many steps had applied before it, and the ids of the steps it was given.
        repairs: Mutex<Vec<(usize, Vec<&'static str>)>>,
        /// The repair fails.
        repair_fails: bool,
        /// The repair waits, for this reason.
        repair_waits: Option<&'static str>,
    }

    impl Fake {
        fn applied(&self) -> usize {
            self.applied.load(Ordering::SeqCst)
        }

        /// The ids of the steps applied so far, in order.
        fn steps(&self) -> Vec<&'static str> {
            self.log.lock().unwrap().clone()
        }

        /// The repairs so far, in order.
        fn repairs(&self) -> Vec<(usize, Vec<&'static str>)> {
            self.repairs.lock().unwrap().clone()
        }

        /// With `outlive`, runs for three lease lifetimes while another node tries every second to take the lease.
        async fn outlive_the_lease(&self) -> anyhow::Result<()> {
            if let Some((clock, other)) = &self.outlive {
                for _ in 0..3 * LEASE_TTL.as_secs() {
                    clock.sleep(Duration::from_secs(1)).await;
                    let taken = other
                        .leases()
                        .acquire(LeaseName::Migrations, "node-other", LEASE_TTL)
                        .await?;
                    assert!(
                        taken.is_none(),
                        "another node took the lease of running work"
                    );
                }
            }
            Ok(())
        }
    }

    impl ApplyStep for Fake {
        fn apply<'a>(&'a self, step: &'a MigrationStep) -> Applying<'a> {
            Box::pin(async move {
                anyhow::ensure!(
                    !(self.refuse_access && step.kind == StepKind::Access),
                    "clickhouse said no"
                );
                self.outlive_the_lease().await?;
                if let Some(thief) = &self.steal {
                    let past = LEASE_TTL + Duration::from_secs(1);
                    thief.step_db_clock(i64::try_from(past.as_micros())?);
                    let taken = thief
                        .leases()
                        .acquire(LeaseName::Migrations, "node-other", LEASE_TTL)
                        .await?;
                    assert!(taken.is_some());
                }
                if let Some((clock, model)) = &self.cut_off {
                    model.set_faults(PgFaults {
                        unavailable_ppm: 1_000_000,
                        ..PgFaults::default()
                    });
                    clock.sleep(2 * LEASE_TTL).await;
                }
                self.applied.fetch_add(1, Ordering::SeqCst);
                self.log.lock().unwrap().push(step.id);
                Ok(())
            })
        }

        fn refusal(&self) -> Refusal<'_> {
            let refused = self
                .refuse_key
                .then(|| "AUTHENTICATION_FAILED for crucible_maint".to_owned());
            Box::pin(async move { refused })
        }

        fn without_service_users(&self) -> Misfit<'_> {
            let without = self.without_users.then(|| "no service users".to_owned());
            Box::pin(async move { Ok(without) })
        }

        fn incomplete(&self) -> Incomplete<'_> {
            let lacking = self.incomplete.map(str::to_owned);
            Box::pin(async move { Ok(lacking) })
        }

        fn repair<'a>(&'a self, steps: &'a [MigrationStep]) -> Repairing<'a> {
            Box::pin(async move {
                self.outlive_the_lease().await?;
                self.repairs
                    .lock()
                    .unwrap()
                    .push((self.applied(), steps.iter().map(|step| step.id).collect()));
                anyhow::ensure!(!self.repair_fails, "the repair failed");
                let replica = || "clickhouse-3:9000".to_owned();
                Ok(match self.repair_waits {
                    Some(reason) => Repaired {
                        unrepaired: Some(Unrepaired {
                            reason: reason.to_owned(),
                            local: false,
                        }),
                        ..Repaired::default()
                    },
                    None => Repaired {
                        replicas: vec![replica()],
                        dropped: vec![(replica(), "span_core".to_owned())],
                        unrepaired: None,
                    },
                })
            })
        }
    }

    /// Runs `body` on a simulated host with an empty `PgModel`.
    fn sim<T>(faults: PgFaults, body: impl AsyncFnOnce(Env, PgModel) -> T + 'static) -> T {
        crucible_sim::run(11, |sim| async move {
            let host = sim.host("node", &sim.disk("node"), 0);
            let model = PgModel::new(host.clock.clone(), sim.rng("pg").as_ref(), faults);
            body(host.env.clone(), model).await
        })
    }

    async fn ledger(model: &PgModel) -> Vec<(String, MigrationKind)> {
        let rows = model.migrations().applied().await.unwrap();
        rows.into_iter().map(|row| (row.id, row.kind)).collect()
    }

    #[test]
    fn steps_are_applied_once_and_recorded_by_kind() {
        sim(PgFaults::default(), async |env, model| {
            let apply = Fake::default();
            apply_steps(&env, &model, "node-a", &steps(), &apply)
                .await
                .unwrap();
            assert_eq!(apply.applied(), 2);
            assert_eq!(
                ledger(&model).await,
                [
                    (
                        "0001_schema_base".to_owned(),
                        MigrationKind::ClickhouseSchema
                    ),
                    (
                        "0002_access_service".to_owned(),
                        MigrationKind::ClickhouseAccess
                    ),
                ]
            );
            // A second run finds both recorded and applies nothing; the released lease is free at once.
            apply_steps(&env, &model, "node-b", &steps(), &apply)
                .await
                .unwrap();
            assert_eq!(apply.applied(), 2);
            // A step whose content changed is applied again, once: its row takes the new checksum.
            let mut changed = steps();
            changed[1].statements = vec!["CREATE USER c".to_owned()];
            for holder in ["node-a", "node-b"] {
                apply_steps(&env, &model, holder, &changed, &apply)
                    .await
                    .unwrap();
                assert_eq!(apply.applied(), 3);
            }
            let rows = model.migrations().applied().await.unwrap();
            assert_eq!(
                rows.iter()
                    .map(|row| (row.id.as_str(), row.checksum.clone()))
                    .collect::<Vec<_>>(),
                [
                    ("0001_schema_base", checksum(&changed[0])),
                    ("0002_access_service", checksum(&changed[1])),
                ]
            );
        });
    }

    #[test]
    fn a_failed_step_is_not_recorded_and_the_lease_is_released() {
        sim(PgFaults::default(), async |env, model| {
            let fail = Fake {
                refuse_access: true,
                ..Fake::default()
            };
            let error = apply_steps(&env, &model, "node-a", &steps(), &fail)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "clickhouse said no");
            assert_eq!(ledger(&model).await.len(), 1);
            let lease = model
                .leases()
                .get(LeaseName::Migrations)
                .await
                .unwrap()
                .unwrap();
            assert!(lease.expires_at < env.clock.wall_now(), "{lease:?}");
            // The next run applies only what is missing.
            let apply = Fake::default();
            apply_steps(&env, &model, "node-b", &steps(), &apply)
                .await
                .unwrap();
            assert_eq!(apply.applied(), 1);
        });
    }

    #[test]
    fn a_migration_waits_for_another_nodes_lease() {
        sim(PgFaults::default(), async |env, model| {
            // Another node holds the lease and stops without releasing it: it expires after its 15 s.
            let other = model
                .leases()
                .acquire(LeaseName::Migrations, "node-other", LEASE_TTL)
                .await
                .unwrap()
                .unwrap();
            let before = env.clock.now();
            let apply = Fake::default();
            apply_steps(&env, &model, "node-a", &steps(), &apply)
                .await
                .unwrap();
            let waited = env.clock.now().saturating_duration_since(before);
            assert!(
                waited >= LEASE_TTL && waited < LEASE_TTL + Duration::from_secs(3),
                "{waited:?}"
            );
            assert_eq!(ledger(&model).await.len(), 2);
            // The stopped node's token is stale now.
            let stale = model.leases().set_cursor(&other, "x").await.unwrap_err();
            assert_eq!(stale, TxError::Fenced);
        });
    }

    #[test]
    fn a_step_that_runs_longer_than_the_lease_keeps_it() {
        sim(PgFaults::default(), async |env, model| {
            // Each step runs for 45 s. The lease is renewed every 5 s meanwhile, so the other node never takes
            // it, and both steps are recorded.
            let slow = Fake {
                outlive: Some((Arc::clone(&env.clock), model.clone())),
                ..Fake::default()
            };
            apply_steps(&env, &model, "node-a", &steps(), &slow)
                .await
                .unwrap();
            assert_eq!(slow.applied(), 2);
            assert_eq!(ledger(&model).await.len(), 2);
        });
    }

    #[test]
    fn a_step_whose_lease_another_node_took_is_not_recorded_under_a_stale_token() {
        sim(PgFaults::default(), async |env, model| {
            let stolen = Fake {
                steal: Some(model.clone()),
                ..Fake::default()
            };
            let error = apply_steps(&env, &model, "node-a", &steps(), &stolen)
                .await
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("the migrations lease was lost while step 0001_schema_base ran"),
                "{error}"
            );
            assert!(ledger(&model).await.is_empty());
        });
    }

    #[test]
    fn a_step_that_cannot_renew_the_lease_ends_before_the_lease_does() {
        sim(PgFaults::default(), async |env, model| {
            // Postgres is unavailable while the step runs, so no renewal gets through: the step ends when the
            // lease's local window does, 2 s before the lease expires and another node could take it.
            let cut = Fake {
                cut_off: Some((Arc::clone(&env.clock), model.clone())),
                ..Fake::default()
            };
            let before = env.clock.now();
            let error = apply_steps(&env, &model, "node-a", &steps(), &cut)
                .await
                .unwrap_err();
            let ran = env.clock.now().saturating_duration_since(before);
            assert!(
                error
                    .to_string()
                    .contains("the migrations lease was lost while step 0001_schema_base ran"),
                "{error}"
            );
            assert!(ran < LEASE_TTL, "{ran:?}");
            model.set_faults(PgFaults::default());
            assert_eq!(cut.applied(), 0);
            assert!(ledger(&model).await.is_empty());
        });
    }

    #[test]
    fn recording_survives_unknown_commits_and_failovers() {
        let faults = PgFaults {
            unavailable_ppm: 150_000,
            commit_unknown_ppm: 200_000,
            spurious_serialization_ppm: 100_000,
            ..PgFaults::default()
        };
        sim(faults, async |env, model| {
            let apply = Fake::default();
            // Faults can exhaust one run's attempts; a rerun continues, and nothing is recorded twice.
            let mut runs = 0;
            while apply_steps(&env, &model, "node-a", &steps(), &apply)
                .await
                .is_err()
            {
                runs += 1;
                assert!(runs < 50, "the migration never got through");
            }
            model.set_faults(PgFaults::default());
            assert_eq!(ledger(&model).await.len(), 2);
        });
    }

    /// The ledger checksum leaves the password digests out: a step recorded under one master key is found under
    /// another and applied once only. A row from before holds the checksum over the whole statements, and still
    /// matches under the key it was recorded with.
    #[test]
    fn steps_are_recorded_without_their_password_digests() {
        let user = |digest: char| {
            step(
                "0002_access_service",
                StepKind::Access,
                &format!(
                    "CREATE USER IF NOT EXISTS b IDENTIFIED WITH sha256_hash BY '{}' SETTINGS PROFILE 'p'",
                    digest.to_string().repeat(64)
                ),
            )
        };
        sim(PgFaults::default(), async move |env, model| {
            let apply = Fake::default();
            apply_steps(&env, &model, "node-a", &[user('a')], &apply)
                .await
                .unwrap();
            apply_steps(&env, &model, "node-b", &[user('b')], &apply)
                .await
                .unwrap();
            assert_eq!(apply.applied(), 1);
            let before = LedgerEntry {
                id: "0003_access_workspace".to_owned(),
                kind: MigrationKind::ClickhouseAccess,
                applied_at: env.clock.wall_now(),
                checksum: checksum_with_digests(&user('a')),
            };
            let mut workspace = user('a');
            workspace.id = "0003_access_workspace";
            assert!(model.migrations().apply(&before).await.unwrap());
            apply_steps(&env, &model, "node-a", &[workspace], &apply)
                .await
                .unwrap();
            assert_eq!(apply.applied(), 1);
        });
    }

    /// What a test's log subscriber writes.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Captured {
        /// What was written since the last call.
        fn take(&self) -> String {
            String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
        }
    }

    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Captures this thread's log, at the server's level, until the guard drops. The simulation runs on this
    /// thread.
    fn capture() -> (Captured, tracing::subscriber::DefaultGuard) {
        let captured = Captured::default();
        let writer = captured.clone();
        let guard = tracing::subscriber::set_default(
            tracing_subscriber::fmt()
                .with_writer(move || writer.clone())
                .with_ansi(false)
                .finish(),
        );
        (captured, guard)
    }

    const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const OTHER_KEY: &str = "0bad0bad0bad0bad0bad0bad0bad0bad0bad0bad0bad0bad0bad0bad0bad0bad";

    /// This version's steps as `--migrate` renders them under `key` in the default configuration: the admin user
    /// `crucible_admin`, `sql.statements_per_hour = 1800` and the SQL workspace profile's defaults.
    fn release_steps(key: &str) -> [MigrationStep; 7] {
        ClickHouse {
            url: "http://localhost:8123".to_owned(),
            admin: Credentials {
                user: "crucible_admin".to_owned(),
                password: "admin-secret".to_owned(),
            },
            master_key: MasterKey::parse(key).unwrap(),
            sql_statements_per_hour: 1_800,
            idle_timeout: None,
            cluster: None,
        }
        .steps(SqlProfile::default())
        .unwrap()
    }

    /// The ledger that crucible 0.1.1 records in the configuration of [`release_steps`]: its four steps with the
    /// checksums that its own code computes (`steps` and `checksum` of the binary, `profile_caps` of
    /// `crucible-plan`, run at the tag `v0.1.1`).
    const LEDGER_0_1_1: [(&str, MigrationKind, &str); 4] = [
        (
            "0001_schema_base",
            MigrationKind::ClickhouseSchema,
            "6c945aaa8b837ff32b9d45bd6c6e706dcc14cfe457a2fb7788c5b643b0942d14",
        ),
        (
            "0002_access_service",
            MigrationKind::ClickhouseAccess,
            "62be73963edae234c6adc63d17bbe6dbad0aa0d6c1791d28e8e6694e1c39ff23",
        ),
        (
            "0003_access_workspace",
            MigrationKind::ClickhouseAccess,
            "80517a4776b6d84eef8c5228348adda358038baff26c203f0615f15e704d7994",
        ),
        (
            "0004_span_usage_aggregate",
            MigrationKind::ClickhouseSchema,
            "353adc83aeb9edd0e807ecf25e11c76a9bfcd2e11a4400966202b9de0405ee56",
        ),
    ];

    /// The steps a start applies on a ledger that 0.1.1 recorded.
    const UPGRADE: [&str; 6] = [
        "0001_schema_base",
        "0002_access_service",
        "0003_access_workspace",
        "0005_mcp_tool_rollup_hourly",
        "0006_trace_heads_service_name",
        "0007_span_status_message_index",
    ];

    /// The ledger that crucible 0.1.4 records in the configuration of [`release_steps`]: its five steps with the
    /// checksums that its own code computes (`steps` and `checksum` of the binary, run on sources whose steps are
    /// those of the tag `v0.1.4`).
    const LEDGER_0_1_4: [(&str, MigrationKind, &str); 5] = [
        (
            "0001_schema_base",
            MigrationKind::ClickhouseSchema,
            "3bf97aa04f0f8af9d9b50395d82c031c7b01392a08a927bbc6bf12af2262215a",
        ),
        (
            "0002_access_service",
            MigrationKind::ClickhouseAccess,
            "f4588d5b895b3e7e02f6074d1e43d8ebc88ec10c7599a8d527951d34c217c8b5",
        ),
        (
            "0003_access_workspace",
            MigrationKind::ClickhouseAccess,
            "9986909410601693fee917bc9e1506614d6c7969952db2eae4ef545f3c6f4c60",
        ),
        (
            "0004_span_usage_aggregate",
            MigrationKind::ClickhouseSchema,
            "353adc83aeb9edd0e807ecf25e11c76a9bfcd2e11a4400966202b9de0405ee56",
        ),
        (
            "0005_mcp_tool_rollup_hourly",
            MigrationKind::ClickhouseSchema,
            "3c20279982ebcb10001145589520b51a4c45b45549352f316a93bcb53b4f43db",
        ),
    ];

    /// The steps a start applies on a ledger that 0.1.4 recorded.
    const UPGRADE_0_1_4: [&str; 3] = [
        "0001_schema_base",
        "0006_trace_heads_service_name",
        "0007_span_status_message_index",
    ];

    /// Records the rows of a ledger that an earlier version wrote.
    async fn record_ledger(env: &Env, model: &PgModel, ledger: &[(&str, MigrationKind, &str)]) {
        for &(id, kind, checksum) in ledger {
            let entry = LedgerEntry {
                id: id.to_owned(),
                kind,
                applied_at: env.clock.wall_now(),
                checksum: checksum.to_owned(),
            };
            assert!(model.migrations().apply(&entry).await.unwrap());
        }
    }

    /// Whether a start's log tells of a step applied, or of one recorded with other content.
    fn applied_something(log: &str) -> bool {
        log.contains("migration step applied") || log.contains("with other content")
    }

    /// A server upgraded from 0.1.1 finds steps 0001 to 0003 recorded with other content, because they render from
    /// the table list and it gained `mcp_tool_rollup_hourly`. Its first start applies them again, with a warning,
    /// and steps 0005 to 0007. The second start and every later one find each step recorded with the content it
    /// applied, so they apply nothing and warn of nothing (contract 6.6).
    #[test]
    fn a_ledger_from_0_1_1_applies_each_changed_step_once() {
        let (log, _guard) = capture();
        sim(PgFaults::default(), async move |env, model| {
            record_ledger(&env, &model, &LEDGER_0_1_1).await;
            let steps = release_steps(KEY);
            for ((id, _, recorded), step) in LEDGER_0_1_1.into_iter().zip(&steps) {
                assert_eq!(step.id, id);
                // Step 0004 is as 0.1.1 shipped it.
                assert_eq!(
                    checksum(step) == recorded,
                    id == "0004_span_usage_aggregate",
                    "{id}"
                );
            }
            let apply = Fake::default();
            apply_steps(&env, &model, "node-a", &steps, &apply)
                .await
                .unwrap();
            assert_eq!(apply.steps(), UPGRADE);
            let first = log.take();
            assert_eq!(first.matches("with other content").count(), 3, "{first}");
            let recorded: Vec<(String, String)> = model
                .migrations()
                .applied()
                .await
                .unwrap()
                .into_iter()
                .map(|row| (row.id, row.checksum))
                .collect();
            let applied: Vec<(String, String)> = steps
                .iter()
                .map(|step| (step.id.to_owned(), checksum(step)))
                .collect();
            assert_eq!(recorded, applied);
            for holder in ["node-b", "node-a"] {
                apply_steps(&env, &model, holder, &steps, &apply)
                    .await
                    .unwrap();
                assert_eq!(apply.steps(), UPGRADE);
                let later = log.take();
                assert!(!applied_something(&later), "{later}");
            }
        });
    }

    /// A server upgraded from 0.1.4 finds step 0001 recorded with other content, because it renders from the table
    /// list, which gained `trace_heads.service_name` and two indexes. Its first start applies step 0001 again, which
    /// changes nothing, then steps 0006 and 0007, and no other step: access step A2, which a start applies before
    /// every later step, names no column that step 0006 adds, so it stays as 0.1.4 recorded it. The second start
    /// and every later one apply nothing (contract 6.6).
    #[test]
    fn a_ledger_from_0_1_4_applies_the_base_and_the_two_new_steps_only() {
        let (log, _guard) = capture();
        sim(PgFaults::default(), async move |env, model| {
            record_ledger(&env, &model, &LEDGER_0_1_4).await;
            let steps = release_steps(KEY);
            for ((id, _, recorded), step) in LEDGER_0_1_4.into_iter().zip(&steps) {
                assert_eq!(step.id, id);
                // Steps 0002 to 0005 are as 0.1.4 shipped them.
                assert_eq!(checksum(step) == recorded, id != "0001_schema_base", "{id}");
            }
            let apply = Fake::default();
            apply_steps(&env, &model, "node-a", &steps, &apply)
                .await
                .unwrap();
            assert_eq!(apply.steps(), UPGRADE_0_1_4);
            let first = log.take();
            assert_eq!(first.matches("with other content").count(), 1, "{first}");
            assert_eq!(
                first.matches("migration step applied and recorded").count(),
                3,
                "{first}"
            );
            for holder in ["node-b", "node-a"] {
                apply_steps(&env, &model, holder, &steps, &apply)
                    .await
                    .unwrap();
                assert_eq!(apply.steps(), UPGRADE_0_1_4);
                let later = log.take();
                assert!(!applied_something(&later), "{later}");
            }
        });
    }

    /// The service identities refuse every master key but the one the deployment was migrated with.
    fn other_key() -> Fake {
        Fake {
            refuse_key: true,
            ..Fake::default()
        }
    }

    /// A start with another master key finds every step recorded, also on a ledger that an upgrade from 0.1.1
    /// brought up to date, so it sends no statement: no identity's password changes (contract 6.6, #114).
    #[test]
    fn a_start_with_another_master_key_applies_nothing() {
        let (log, _guard) = capture();
        for upgraded in [false, true] {
            let log = log.clone();
            sim(PgFaults::default(), async move |env, model| {
                if upgraded {
                    record_ledger(&env, &model, &LEDGER_0_1_1).await;
                }
                let right = Fake::default();
                apply_steps(&env, &model, "node-a", &release_steps(KEY), &right)
                    .await
                    .unwrap();
                let _ = log.take();
                let wrong = other_key();
                apply_steps(&env, &model, "node-b", &release_steps(OTHER_KEY), &wrong)
                    .await
                    .unwrap();
                assert!(wrong.steps().is_empty(), "upgraded: {upgraded}");
                let other = log.take();
                assert!(!applied_something(&other), "{other}");
            });
        }
    }

    /// The first start after an upgrade from 0.1.1 uses another master key. The service identities refuse it, so
    /// the steps that 0.1.1 recorded with other content are not applied again under it (access step A2 would give
    /// the probe identities that key's passwords); only steps 0005 to 0007, which are new and hold no password,
    /// apply. The next start, with the right key, applies the changed steps once (contract 6.6, #114).
    #[test]
    fn an_upgrade_started_with_another_master_key_applies_no_changed_step() {
        let (log, _guard) = capture();
        sim(PgFaults::default(), async move |env, model| {
            record_ledger(&env, &model, &LEDGER_0_1_1).await;
            let wrong = other_key();
            let Some(Unfinished::Deferred(deferred)) =
                apply_steps(&env, &model, "node-a", &release_steps(OTHER_KEY), &wrong)
                    .await
                    .unwrap()
            else {
                panic!("the changed steps wait for the right key");
            };
            assert_eq!(wrong.steps(), UPGRADE[3..]);
            // `crucible migrate` fails with this, so it says which steps wait, why, and what to run.
            assert_eq!(deferred.steps, UPGRADE[..3]);
            let said = deferred.to_string();
            for needed in [
                "steps 0001_schema_base, 0002_access_service, 0003_access_workspace",
                "refuse this server's master key (AUTHENTICATION_FAILED for crucible_maint)",
                "`crucible migrate` again with the master key this deployment was migrated with",
            ] {
                assert!(said.contains(needed), "{needed:?} is missing from: {said}");
            }
            let refused = log.take();
            assert_eq!(
                refused
                    .matches("refuse this node's master key, so it is not applied again")
                    .count(),
                3,
                "{refused}"
            );
            assert!(!refused.contains("with other content"), "{refused}");
            let steps = release_steps(KEY);
            let right = Fake::default();
            let deferred = apply_steps(&env, &model, "node-b", &steps, &right)
                .await
                .unwrap();
            assert_eq!(deferred, None);
            assert_eq!(right.steps(), UPGRADE[..3]);
            let recorded: Vec<(String, String)> = model
                .migrations()
                .applied()
                .await
                .unwrap()
                .into_iter()
                .map(|row| (row.id, row.checksum))
                .collect();
            let applied: Vec<(String, String)> = steps
                .iter()
                .map(|step| (step.id.to_owned(), checksum(step)))
                .collect();
            assert_eq!(recorded, applied);
            let later = Fake::default();
            apply_steps(&env, &model, "node-a", &steps, &later)
                .await
                .unwrap();
            assert!(later.steps().is_empty());
        });
    }

    /// A server started without `--migrate` opens ingest only once the ledger records every step of its version,
    /// so its shipper never writes before step 0005 has copied the minute rollup. Until then the reason names the
    /// missing steps and the two ways to apply them (contract 1.7).
    #[test]
    fn a_server_without_migrate_waits_until_every_step_is_recorded() {
        sim(PgFaults::default(), async |env, model| {
            record_ledger(&env, &model, &LEDGER_0_1_1).await;
            let error = format!(
                "{:#}",
                ensure_migrated(&model, &Fake::default()).await.unwrap_err()
            );
            assert!(
                error.contains(
                    "steps 0005_mcp_tool_rollup_hourly, 0006_trace_heads_service_name, \
                     0007_span_status_message_index"
                ) && error.contains("run `crucible migrate`")
                    && error.contains("--migrate"),
                "{error}"
            );
            apply_steps(
                &env,
                &model,
                "node-a",
                &release_steps(KEY),
                &Fake::default(),
            )
            .await
            .unwrap();
            ensure_migrated(&model, &Fake::default()).await.unwrap();
        });
    }

    /// A ledger that records access step A1 over a ClickHouse that holds none of the service users, such as a
    /// single-server deployment's ledger beside a new cluster, is refused before any step with the reason: with the
    /// steps it records unchanged, which a migration used to pass over and report applied, and with steps that
    /// changed, whose missing users used to read as a refused master key. A server without `--migrate` refuses it
    /// too, although every step is recorded.
    #[test]
    fn a_ledger_of_another_clickhouse_is_refused_before_any_step() {
        let empty = || Fake {
            without_users: true,
            refuse_key: true,
            ..Fake::default()
        };
        sim(PgFaults::default(), async move |env, model| {
            apply_steps(
                &env,
                &model,
                "node-a",
                &release_steps(KEY),
                &Fake::default(),
            )
            .await
            .unwrap();
            let recorded = ledger(&model).await;
            let clickhouse = empty();
            let error = apply_steps(&env, &model, "node-b", &release_steps(KEY), &clickhouse)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "no service users");
            assert!(clickhouse.steps().is_empty());
            assert_eq!(ledger(&model).await, recorded);
            let error = ensure_migrated(&model, &empty()).await.unwrap_err();
            assert_eq!(error.to_string(), "no service users");
        });
        sim(PgFaults::default(), async move |env, model| {
            record_ledger(&env, &model, &LEDGER_0_1_1).await;
            let clickhouse = empty();
            let error = apply_steps(&env, &model, "node-a", &release_steps(KEY), &clickhouse)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "no service users");
            assert!(clickhouse.steps().is_empty());
        });
    }

    /// A ClickHouse without the service users is what a first migration finds, also after a run that failed between
    /// step 0001 and access step A1, which creates them: a ledger that does not record A1 applies every step, and its
    /// Postgres rows do not count.
    #[test]
    fn a_ledger_without_access_step_a1_migrates_a_clickhouse_without_service_users() {
        sim(PgFaults::default(), async |env, model| {
            let postgres = LedgerEntry {
                id: "V1__init".to_owned(),
                kind: MigrationKind::Postgres,
                applied_at: env.clock.wall_now(),
                checksum: "0".repeat(64),
            };
            assert!(model.migrations().apply(&postgres).await.unwrap());
            let new = Fake {
                without_users: true,
                ..Fake::default()
            };
            let steps = release_steps(KEY);
            apply_steps(&env, &model, "node-a", &steps[..1], &new)
                .await
                .unwrap();
            apply_steps(&env, &model, "node-a", &steps, &new)
                .await
                .unwrap();
            let ids: Vec<&str> = LEDGER_ORDER.iter().map(|(id, _)| *id).collect();
            assert_eq!(new.steps(), ids);
        });
    }

    /// What `incomplete` answers for a replica that lacks Crucible's objects.
    const LACKING: &str = "replica clickhouse-3:9000 in cluster crucible lacks Crucible's tables, users or row \
                           policies (0 of 19 tables)";

    /// Every row of the ledger: its id, its checksum and when it was recorded.
    async fn rows(model: &PgModel) -> Vec<(String, String, crucible_records::Timestamp)> {
        let rows = model.migrations().applied().await.unwrap();
        rows.into_iter()
            .map(|row| (row.id, row.checksum, row.applied_at))
            .collect()
    }

    /// Whether the migrations lease is free, released or expired.
    async fn lease_free(env: &Env, model: &PgModel) -> bool {
        let lease = model.leases().get(LeaseName::Migrations).await.unwrap();
        lease.is_none_or(|lease| lease.expires_at < env.clock.wall_now())
    }

    /// A replica that lacks what the others hold, under a ledger that records every step of this version with its
    /// current content, gets it from one repair given every step, under the migrations lease, which a repair that
    /// outlives the lease keeps. No step applies, the ledger stays as it was, the lease is released, and the log names
    /// the registration dropped and the replica repaired.
    #[test]
    fn a_replica_that_lacks_the_objects_is_repaired_once_under_the_lease_and_no_step_applies() {
        let (log, _guard) = capture();
        sim(PgFaults::default(), async move |env, model| {
            let steps = release_steps(KEY);
            apply_steps(&env, &model, "node-a", &steps, &Fake::default())
                .await
                .unwrap();
            let recorded = rows(&model).await;
            let _ = log.take();
            let lacking = Fake {
                incomplete: Some(LACKING),
                outlive: Some((Arc::clone(&env.clock), model.clone())),
                ..Fake::default()
            };
            let unfinished = apply_steps(&env, &model, "node-b", &steps, &lacking)
                .await
                .unwrap();
            assert_eq!(unfinished, None);
            assert!(lacking.steps().is_empty());
            let ids: Vec<&str> = LEDGER_ORDER.iter().map(|(id, _)| *id).collect();
            assert_eq!(lacking.repairs(), [(0, ids)]);
            assert_eq!(rows(&model).await, recorded);
            assert!(lease_free(&env, &model).await);
            let said = log.take();
            for needed in [
                "dropped the registration that a replica rebuilt under the same name left in Keeper, so it can \
                 create the table again",
                "created Crucible's tables, users and row policies on a replica that lacked them; it fetches the \
                 existing rows from the other replicas",
                "clickhouse-3:9000",
                "span_core",
            ] {
                assert!(said.contains(needed), "{needed:?} is missing from: {said}");
            }
            assert!(!applied_something(&said), "{said}");
        });
    }

    /// A replica that lacks the objects while the ledger does not record a step of this version, or records one with
    /// other content, is refused before anything changes: the refusal names the replica, the steps and how to bring
    /// the replica in, and nothing is applied or repaired.
    #[test]
    fn a_replica_that_lacks_the_objects_is_refused_while_a_step_is_still_to_apply() {
        sim(PgFaults::default(), async |env, model| {
            record_ledger(&env, &model, &LEDGER_0_1_4).await;
            let recorded = rows(&model).await;
            let lacking = Fake {
                incomplete: Some(LACKING),
                ..Fake::default()
            };
            let error = apply_steps(&env, &model, "node-a", &release_steps(KEY), &lacking)
                .await
                .unwrap_err()
                .to_string();
            for needed in [
                LACKING,
                "the migrations ledger in Postgres does not record ClickHouse migration steps 0001_schema_base, \
                 0006_trace_heads_service_name, 0007_span_status_message_index with this version's content, so \
                 nothing was changed",
                "Remove the replica from the cluster in remote_servers on every replica, migrate (crucible \
                 migrate, or start one server with --migrate), then add the replica back and migrate again",
            ] {
                assert!(
                    error.contains(needed),
                    "{needed:?} is missing from: {error}"
                );
            }
            assert!(lacking.steps().is_empty());
            assert!(lacking.repairs().is_empty());
            assert_eq!(rows(&model).await, recorded);
            assert!(lease_free(&env, &model).await);
        });
    }

    /// A repair that fails leaves the ledger as it was and releases the lease; the next run repairs again.
    #[test]
    fn a_failed_repair_leaves_the_ledger_and_releases_the_lease() {
        sim(PgFaults::default(), async |env, model| {
            let steps = release_steps(KEY);
            apply_steps(&env, &model, "node-a", &steps, &Fake::default())
                .await
                .unwrap();
            let recorded = rows(&model).await;
            let failing = Fake {
                incomplete: Some(LACKING),
                repair_fails: true,
                ..Fake::default()
            };
            let error = apply_steps(&env, &model, "node-b", &steps, &failing)
                .await
                .unwrap_err();
            assert_eq!(error.to_string(), "the repair failed");
            assert!(failing.steps().is_empty());
            assert_eq!(rows(&model).await, recorded);
            assert!(lease_free(&env, &model).await);
        });
    }

    /// A repair that waits, for a replica that is down or for the master key the deployment was migrated with, is
    /// answered, so that `crucible migrate` fails with its reason; no step applies and the ledger stays as it was.
    #[test]
    fn a_repair_that_waits_is_answered_with_its_reason() {
        sim(PgFaults::default(), async |env, model| {
            let steps = release_steps(KEY);
            apply_steps(&env, &model, "node-a", &steps, &Fake::default())
                .await
                .unwrap();
            let recorded = rows(&model).await;
            let waiting = Fake {
                incomplete: Some(LACKING),
                repair_waits: Some("clickhouse-2:9000 did not answer"),
                ..Fake::default()
            };
            let unfinished = apply_steps(&env, &model, "node-b", &steps, &waiting)
                .await
                .unwrap()
                .expect("the repair waits");
            assert_eq!(
                unfinished,
                Unfinished::Unrepaired(Unrepaired {
                    reason: "clickhouse-2:9000 did not answer".to_owned(),
                    local: false,
                })
            );
            assert_eq!(unfinished.to_string(), "clickhouse-2:9000 did not answer");
            assert!(waiting.steps().is_empty());
            assert_eq!(rows(&model).await, recorded);
            assert!(lease_free(&env, &model).await);
        });
    }

    /// With no replica that lacks the objects, no repair runs, and the steps the ledger lacks apply as before.
    #[test]
    fn a_cluster_whose_replicas_hold_everything_is_not_repaired() {
        sim(PgFaults::default(), async |env, model| {
            let apply = Fake::default();
            for holder in ["node-a", "node-b"] {
                apply_steps(&env, &model, holder, &release_steps(KEY), &apply)
                    .await
                    .unwrap();
            }
            assert!(apply.repairs().is_empty());
            assert_eq!(apply.applied(), LEDGER_ORDER.len());
        });
    }

    /// Without a ledger, a replica that lacks the objects is repaired before any step, and every step applies after
    /// the repair; a repair that waits is answered, and then no step applies. With no such replica nothing is
    /// repaired and every step applies.
    #[test]
    fn without_a_ledger_the_repair_comes_before_the_steps() {
        sim(PgFaults::default(), async |_env, _model| {
            let steps = release_steps(KEY);
            let ids: Vec<&str> = LEDGER_ORDER.iter().map(|(id, _)| *id).collect();
            let lacking = Fake {
                incomplete: Some(LACKING),
                ..Fake::default()
            };
            assert_eq!(apply_without_ledger(&steps, &lacking).await.unwrap(), None);
            assert_eq!(lacking.repairs(), [(0, ids.clone())]);
            assert_eq!(lacking.steps(), ids);
            let waiting = Fake {
                incomplete: Some(LACKING),
                repair_waits: Some("the service identities refuse this server's master key"),
                ..Fake::default()
            };
            let unrepaired = apply_without_ledger(&steps, &waiting)
                .await
                .unwrap()
                .expect("the repair waits");
            assert_eq!(
                unrepaired.reason,
                "the service identities refuse this server's master key"
            );
            assert!(waiting.steps().is_empty());
            let healthy = Fake::default();
            assert_eq!(apply_without_ledger(&steps, &healthy).await.unwrap(), None);
            assert!(healthy.repairs().is_empty());
            assert_eq!(healthy.steps(), ids);
        });
    }

    #[test]
    fn the_checksum_depends_on_every_statement() {
        let a = checksum(&steps()[0]);
        assert_eq!(a.len(), 64);
        assert_eq!(a, checksum(&steps()[0]));
        assert_ne!(a, checksum(&steps()[1]));
        let mut split = steps()[0].clone();
        split.statements = vec!["CREATE ".to_owned(), "TABLE a".to_owned()];
        assert_ne!(a, checksum(&split));
    }
}
