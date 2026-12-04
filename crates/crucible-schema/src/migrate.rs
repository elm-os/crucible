//! Migration steps as data (contract sections 6.6 and 7.3).
//!
//! The ledger order is fixed: the base schema, then access step A1 (service identities and one `USING 1` policy
//! per base table), then access step A2 (the SQL workspace), then the later schema steps in the order they were
//! added. A1 precedes every workspace step, so no workspace policy can exist on a table before the service policy
//! does. A later schema step that adds a base table must include [`crate::service_policy`] for it.
//!
//! The base schema always creates the tables as [`TABLES`] describes them now. A later schema step brings a
//! database that an older base schema created to the same shape, and changes nothing on a new one. The later
//! schema steps, in ledger order:
//!
//! - [`schema_span_usage_aggregate`] (0004) adds `span_core.usage_aggregate`;
//! - [`schema_mcp_tool_rollup_hourly`] (0005) adds `mcp_tool_rollup_hourly` and copies the minute rollup into it;
//! - [`schema_trace_heads_service_name`] (0006) adds `trace_heads.service_name` and its set index;
//! - [`schema_span_status_message_index`] (0007) adds the text index of `span_core.status_message`.
//!
//! A start applies again, in ledger order, every recorded step whose content changed, so a changed A2 applies
//! before the later schema steps. A column that a later schema step adds to a table with a curated view therefore
//! stays out of the SQL workspace ([`crate::ColumnDef::sql_readable`]): A2 grants and views every readable column,
//! so it would change and name the column before the step adds it.

use crucible_records::{TableId, Uuid};

use crate::access::{AccessParams, ingest_grant, mask_grant, service_policy, service_statements};
use crate::ddl::{
    CLUSTERED_DDL_SETTINGS, DATABASE, Granularity, Ident, SQL_DATABASE, Variant, column_definition,
    create_database, create_table, index_definition,
};
use crate::table::{PROJECT_ID, TableDef};
use crate::tables::{TABLES, table};

/// The column that [`schema_span_usage_aggregate`] adds.
const USAGE_AGGREGATE: &str = "usage_aggregate";

/// The column that [`schema_trace_heads_service_name`] adds, with its index.
const SERVICE_NAME: &str = "service_name";

/// The column whose index [`schema_span_status_message_index`] adds.
const STATUS_MESSAGE: &str = "status_message";

/// Schema step or access step.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum StepKind {
    /// Databases and tables (contract section 6).
    Schema,
    /// Identities, grants and row policies (contract section 7).
    Access,
}

/// The stable ledger id of the base schema step.
pub const SCHEMA_BASE: &str = "0001_schema_base";
/// The stable ledger id of access step A1.
pub const ACCESS_SERVICE: &str = "0002_access_service";
/// The stable ledger id of access step A2.
pub const ACCESS_WORKSPACE: &str = "0003_access_workspace";

/// The stable ledger id of the schema step that adds `span_core.usage_aggregate`.
pub const SCHEMA_SPAN_USAGE_AGGREGATE: &str = "0004_span_usage_aggregate";

/// The stable ledger id of the schema step that adds `mcp_tool_rollup_hourly` and copies the minute rollup
/// into it.
pub const SCHEMA_MCP_TOOL_ROLLUP_HOURLY: &str = "0005_mcp_tool_rollup_hourly";

/// The stable ledger id of the schema step that adds `trace_heads.service_name` and its index.
pub const SCHEMA_TRACE_HEADS_SERVICE_NAME: &str = "0006_trace_heads_service_name";

/// The stable ledger id of the schema step that adds the text index of `span_core.status_message`.
pub const SCHEMA_SPAN_STATUS_MESSAGE_INDEX: &str = "0007_span_status_message_index";

/// Every step id in ledger order.
pub const LEDGER_ORDER: [(&str, StepKind); 7] = [
    (SCHEMA_BASE, StepKind::Schema),
    (ACCESS_SERVICE, StepKind::Access),
    (ACCESS_WORKSPACE, StepKind::Access),
    (SCHEMA_SPAN_USAGE_AGGREGATE, StepKind::Schema),
    (SCHEMA_MCP_TOOL_ROLLUP_HOURLY, StepKind::Schema),
    (SCHEMA_TRACE_HEADS_SERVICE_NAME, StepKind::Schema),
    (SCHEMA_SPAN_STATUS_MESSAGE_INDEX, StepKind::Schema),
];

/// The `marker_epoch` of the row of `mcp_tool_rollup_hourly` that records a finished copy of the minute rollup
/// ([`schema_mcp_tool_rollup_hourly`]). Like every marker row it has the nil project, so no read sees it. Its
/// time is the epoch, so it sits in partition `197001`, which holds no project's rows and which retention never
/// drops. No WAL has this epoch: a WAL epoch carries the time it was made. A marker purge (contract 5.5) has to
/// keep this row and [`HOURLY_COPY_STARTED`]: without them the step takes the copy for unfinished.
pub const HOURLY_COPY_DONE: Uuid =
    Uuid::from_bytes([0, 0, 0, 0, 0, 0, 0x70, 0, 0x80, 0, 0, 0, 0, 0, 0, 1]);

/// The `marker_epoch` of the row of `mcp_tool_rollup_hourly` that records a started copy, in partition `197001`
/// like [`HOURLY_COPY_DONE`]. The step writes it before the copy, so a later run that finds it without the record
/// of a finished copy knows that a copy began and did not finish, also one that ClickHouse still runs after its
/// server stopped and that has written no row yet.
pub const HOURLY_COPY_STARTED: Uuid =
    Uuid::from_bytes([0, 0, 0, 0, 0, 0, 0x70, 0, 0x80, 0, 0, 0, 0, 0, 0, 2]);

/// The partition of the row that records a finished copy.
const COPY_DONE_PARTITION: &str = "197001";

/// The settings of [`schema_mcp_tool_rollup_hourly`] beyond the variant's DDL settings. The copy may run for a
/// while on a large minute rollup: the server ends it after an hour, and the client waits for that limit. It
/// spills its grouping to disk past 256 MiB and inserts in blocks of at most 262,144 rows, so it fits the 1.5 GB
/// that a small ClickHouse server is given. Content deduplication is off, so a copy that an operator started
/// again after an interrupted one (see the step) lands whole.
const COPY_SETTINGS: [(&str, &str); 5] = [
    ("max_execution_time", "3600"),
    ("max_bytes_before_external_group_by", "268435456"),
    ("min_insert_block_size_rows", "262144"),
    ("min_insert_block_size_bytes", "67108864"),
    ("insert_deduplicate", "0"),
];

/// One forward-only, idempotent migration step. `id` is the key of the Postgres `schema_migrations` ledger.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct MigrationStep {
    /// The stable ledger id.
    pub id: &'static str,
    /// Schema or access.
    pub kind: StepKind,
    /// The statements, run in order as `crucible_admin`. Each is idempotent, so a step that failed part-way is
    /// simply applied again.
    pub statements: Vec<String>,
    /// Settings sent with every statement of the step.
    pub settings: &'static [(&'static str, &'static str)],
}

/// What sets apart, on the clustered rendering, a statement that builds an object on every replica.
const ON_CLUSTER: &str = " ON CLUSTER ";

impl MigrationStep {
    /// The statements that build one of Crucible's objects on each replica, in the step's order: on the clustered
    /// rendering, exactly those that carry `ON CLUSTER`. On a replica that lacks the step's databases, tables,
    /// users, roles, row policies or views they create what the other replicas hold, and they change nothing where
    /// those exist. The step's other statements are its data statements, guards and inserts, which run on the
    /// replica the store talks to, and whose rows reach every replica by replication.
    pub fn replica_objects(&self) -> Vec<&str> {
        self.statements
            .iter()
            .map(String::as_str)
            .filter(|statement| statement.contains(ON_CLUSTER))
            .collect()
    }
}

/// The tables that the data statements of step `id` read: a replica that runs them must hold those tables' rows,
/// or their guards miss a canary row or the record of a finished copy and write it again. `sql_probe` for the
/// canary rows of access step A2, and both tiers of the MCP tool rollup for the copy of step 0005; empty for a step
/// without data statements.
pub fn guard_tables(id: &str) -> &'static [TableId] {
    match id {
        ACCESS_WORKSPACE => &[TableId::SqlProbe],
        SCHEMA_MCP_TOOL_ROLLUP_HOURLY => &[TableId::McpToolRollupHourly, TableId::McpToolRollup],
        _ => &[],
    }
}

/// `statement` without the `ON CLUSTER <cluster>` clause that the clustered rendering gives it, so that it runs on
/// the replica it is sent to alone; nothing else changes, and a statement without the clause comes back as it is.
pub fn on_this_replica(statement: &str, cluster: &Ident) -> String {
    statement.replacen(&format!("{ON_CLUSTER}{cluster}"), "", 1)
}

/// The base schema: both databases and every table.
pub fn schema_base(variant: &Variant, granularity: Granularity) -> MigrationStep {
    let mut statements = vec![
        create_database(DATABASE, variant),
        create_database(SQL_DATABASE, variant),
    ];
    statements.extend(
        TABLES
            .iter()
            .map(|def| create_table(def, variant, granularity)),
    );
    MigrationStep {
        id: SCHEMA_BASE,
        kind: StepKind::Schema,
        statements,
        settings: variant.ddl_settings(),
    }
}

/// `ALTER TABLE ... ADD COLUMN IF NOT EXISTS` of the column `name` of `def`, with the type and codec the
/// definition gives it and after the column before it there, so a table the statement migrated has the shape of
/// a table the base schema creates.
fn add_column(def: &TableDef, variant: &Variant, name: &str) -> Option<String> {
    def.columns
        .windows(2)
        .find(|pair| pair[1].name == name)
        .map(|pair| {
            format!(
                "ALTER TABLE {DATABASE}.{}{} ADD COLUMN IF NOT EXISTS {} AFTER `{}`",
                def.name(),
                variant.on_cluster(),
                column_definition(&pair[1]),
                pair[0].name
            )
        })
}

/// `ALTER TABLE ... ADD INDEX IF NOT EXISTS` of the index on `column` of `def`, as the definition gives it and
/// after the index before it there, so a table the statement migrated has the shape of a table the base schema
/// creates. ClickHouse builds the index for the parts written from then on and for the parts that merges write; a
/// read of a part without it tests every row of the part.
fn add_index(def: &TableDef, variant: &Variant, column: &str) -> Option<String> {
    def.indexes
        .windows(2)
        .find(|pair| pair[1].column == column)
        .map(|pair| {
            format!(
                "ALTER TABLE {DATABASE}.{}{} ADD INDEX IF NOT EXISTS {} AFTER idx_{}",
                def.name(),
                variant.on_cluster(),
                index_definition(&pair[1]),
                pair[0].column
            )
        })
}

/// Adds the column `usage_aggregate` to `span_core`, after `row_digest` (contracts 3.1 and 6.6): set on a span
/// with a descendant that carries usage or cost, which token and cost sums leave out. A migrated table and a new
/// one have the same shape. Rows written before the step read 0.
pub fn schema_span_usage_aggregate(variant: &Variant) -> MigrationStep {
    MigrationStep {
        id: SCHEMA_SPAN_USAGE_AGGREGATE,
        kind: StepKind::Schema,
        statements: add_column(table(TableId::SpanCore), variant, USAGE_AGGREGATE)
            .into_iter()
            .collect(),
        settings: variant.ddl_settings(),
    }
}

/// The settings of the hourly step on a variant: the variant's DDL settings, then [`COPY_SETTINGS`].
fn hourly_step_settings(variant: &Variant) -> &'static [(&'static str, &'static str)] {
    const SINGLE: [(&str, &str); 5] = COPY_SETTINGS;
    const CLUSTERED: [(&str, &str); 10] = [
        CLUSTERED_DDL_SETTINGS[0],
        CLUSTERED_DDL_SETTINGS[1],
        CLUSTERED_DDL_SETTINGS[2],
        CLUSTERED_DDL_SETTINGS[3],
        CLUSTERED_DDL_SETTINGS[4],
        COPY_SETTINGS[0],
        COPY_SETTINGS[1],
        COPY_SETTINGS[2],
        COPY_SETTINGS[3],
        COPY_SETTINGS[4],
    ];
    const CLOUD: [(&str, &str); 7] = [
        ("alter_sync", "2"),
        ("wait_end_of_query", "1"),
        COPY_SETTINGS[0],
        COPY_SETTINGS[1],
        COPY_SETTINGS[2],
        COPY_SETTINGS[3],
        COPY_SETTINGS[4],
    ];
    match variant {
        Variant::SingleNode => &SINGLE,
        Variant::Clustered { .. } => &CLUSTERED,
        Variant::Cloud => &CLOUD,
    }
}

/// `toUUID('...')` of a UUID literal.
fn uuid_sql(id: Uuid) -> String {
    format!("toUUID('{id}')")
}

/// The condition that the copy of the minute rollup into its hourly tier has not finished: the tier holds no row
/// of [`HOURLY_COPY_DONE`].
fn copy_unfinished(tier: &TableDef) -> String {
    format!(
        "(SELECT count() FROM {DATABASE}.{} WHERE {PROJECT_ID} = {} AND marker_epoch = {} AND _partition_id = \
         '{COPY_DONE_PARTITION}') = 0",
        tier.name(),
        uuid_sql(Uuid::NIL),
        uuid_sql(HOURLY_COPY_DONE)
    )
}

/// `INSERT INTO <tier> SELECT ... FROM <minute> GROUP BY ...`: every row of the minute rollup, merged per key with
/// its minute cut to the hour, so that each hourly row holds what the minute rows of its hour hold. Marker rows
/// (the nil project) keep their `marker_epoch` and `marker_batch_seq`, so the block of every batch whose minute
/// pair the copy took reads as present in the tier as well, and the shipper does not send that batch's hourly
/// rows a second time when it recovers the batch. Data rows get zero marker columns, as the shipper writes them.
/// Nothing is copied once the copy has finished.
fn copy_minute_rollup(minute: &TableDef, tier: &TableDef) -> String {
    let nil = uuid_sql(Uuid::NIL);
    let tier_time = tier.retention.time_column;
    let (mut select, mut group) = (Vec::new(), Vec::new());
    for (from, to) in minute.columns.iter().zip(tier.columns) {
        let key = match to.ty.agg_fn() {
            Some(f) => {
                select.push(format!("{f}({})", from.name));
                continue;
            }
            None => match to.name {
                name if name == tier_time => format!("toStartOfHour({})", from.name),
                "marker_epoch" => format!("if({PROJECT_ID} = {nil}, marker_epoch, {nil})"),
                "marker_batch_seq" => format!("if({PROJECT_ID} = {nil}, marker_batch_seq, 0)"),
                _ => {
                    select.push(from.name.to_owned());
                    group.push(from.name.to_owned());
                    continue;
                }
            },
        };
        // An expression is grouped by an alias that names no column of the minute rollup.
        let alias = format!("copied_{}", to.name);
        select.push(format!("{key} AS {alias}"));
        group.push(alias);
    }
    let columns: Vec<&str> = tier.columns.iter().map(|c| c.name).collect();
    format!(
        "INSERT INTO {DATABASE}.{} ({}) SELECT {} FROM {DATABASE}.{} WHERE {} GROUP BY {}",
        tier.name(),
        columns.join(", "),
        select.join(", "),
        minute.name(),
        copy_unfinished(tier),
        group.join(", ")
    )
}

/// Adds `mcp_tool_rollup_hourly`, the hourly tier of `mcp_tool_rollup` (contract 3.10), and copies the minute
/// rollup into it once:
///
/// 1. the table, the grants of `crucible_ingest` and `crucible_maint` on it, and its service policy (contract
///    7.3), each idempotent;
/// 2. a refusal when the tier holds rows but no record of a finished copy: an earlier copy began (the record of
///    its start is a row) and did not finish, or ClickHouse still runs it, and the message says how to end it and
///    start again;
/// 3. the row that records the start of the copy ([`HOURLY_COPY_STARTED`]), unless the copy has finished;
/// 4. the copy ([`copy_minute_rollup`]), unless it has finished;
/// 5. the row that records the finished copy ([`HOURLY_COPY_DONE`]), unless it is there.
///
/// Steps 3 to 5 do nothing once the copy has finished, so the step can run on every start, as it does without
/// Postgres. The shipper writes both tiers of every batch from this version on, and the step runs before the
/// shipper starts, so every operation reaches the tier once: through the copy when its minute row was stored
/// before the step, and through the shipper otherwise. Operations that a server of an earlier version ships after
/// the step reach the minute rollup only.
pub fn schema_mcp_tool_rollup_hourly(variant: &Variant, admin_user: &Ident) -> MigrationStep {
    let minute = table(TableId::McpToolRollup);
    let tier = table(TableId::McpToolRollupHourly);
    let on = variant.on_cluster();
    let unfinished = copy_unfinished(tier);
    let refuse = format!(
        "SELECT throwIf((SELECT count() FROM {DATABASE}.{name}) > 0 AND {unfinished}, 'An earlier copy of \
         {DATABASE}.{minute} into {DATABASE}.{name} did not finish, so the hourly table is incomplete. Stop \
         every Crucible server. Then, as the ClickHouse admin user, end the copy in case ClickHouse still runs \
         it, with KILL QUERY WHERE query LIKE \\'INSERT INTO {DATABASE}.{name}%\\' SYNC, empty the table with \
         TRUNCATE TABLE {DATABASE}.{name}, and migrate again (crucible migrate, or crucible serve --migrate).')",
        name = tier.name(),
        minute = minute.name(),
    );
    let record = |epoch: Uuid| {
        format!(
            "INSERT INTO {DATABASE}.{} ({PROJECT_ID}, marker_epoch, marker_at) SELECT {}, {}, now() WHERE \
             {unfinished}",
            tier.name(),
            uuid_sql(Uuid::NIL),
            uuid_sql(epoch)
        )
    };
    MigrationStep {
        id: SCHEMA_MCP_TOOL_ROLLUP_HOURLY,
        kind: StepKind::Schema,
        statements: vec![
            // The tier's partition is monthly, so the granularity option changes nothing.
            create_table(tier, variant, Granularity::Day),
            ingest_grant(tier, &on),
            mask_grant(tier, &on),
            service_policy(tier.id, variant, admin_user),
            refuse,
            record(HOURLY_COPY_STARTED),
            copy_minute_rollup(minute, tier),
            record(HOURLY_COPY_DONE),
        ],
        settings: hourly_step_settings(variant),
    }
}

/// Adds the column `service_name` to `trace_heads`, after `version`, and its set index, after the environment's
/// (contracts 3.9 and 6.6): the head span's `service.name`, which the trace list's service filter tests. A
/// migrated table and a new one have the same shape. Rows written before the step read `""`, so the filter
/// matches none of them. The column is not SQL-readable ([`crate::ColumnDef::sql_readable`]). The step holds
/// object statements only.
pub fn schema_trace_heads_service_name(variant: &Variant) -> MigrationStep {
    let def = table(TableId::TraceHeads);
    MigrationStep {
        id: SCHEMA_TRACE_HEADS_SERVICE_NAME,
        kind: StepKind::Schema,
        statements: [
            add_column(def, variant, SERVICE_NAME),
            add_index(def, variant, SERVICE_NAME),
        ]
        .into_iter()
        .flatten()
        .collect(),
        settings: variant.ddl_settings(),
    }
}

/// Adds the text index of `span_core.status_message`, after the name's (contract 6.6): the message's words,
/// lowercased, for full-text search over status messages. A migrated table and a new one have the same shape.
/// The step holds that object statement only and materializes nothing: the parts written before it get the
/// index when merges rewrite them, and a read tests the rows of a part without it.
pub fn schema_span_status_message_index(variant: &Variant) -> MigrationStep {
    MigrationStep {
        id: SCHEMA_SPAN_STATUS_MESSAGE_INDEX,
        kind: StepKind::Schema,
        statements: add_index(table(TableId::SpanCore), variant, STATUS_MESSAGE)
            .into_iter()
            .collect(),
        settings: variant.ddl_settings(),
    }
}

/// Access step A1: the four generated service identities with their profiles and quota, their grants, and the
/// service policy of every base table.
pub fn access_service(variant: &Variant, params: &AccessParams) -> MigrationStep {
    MigrationStep {
        id: ACCESS_SERVICE,
        kind: StepKind::Access,
        statements: service_statements(variant, params),
        settings: variant.ddl_settings(),
    }
}

/// Permissive or restrictive: every workspace predicate is created in both forms (contract section 7.4).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum PolicyForm {
    /// `AS PERMISSIVE`.
    Permissive,
    /// `AS RESTRICTIVE`.
    Restrictive,
}

/// One action of access step A2. This is the step's shape only: the SQL workspace milestone renders the
/// statements.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum WorkspaceAction {
    /// Verify with [`crate::service_policy_check`] that every base table has its service policy. Always first.
    VerifyServicePolicies,
    /// Create the role `crucible_sql_reader`.
    CreateRole,
    /// Create the settings profile `crucible_sql_profile`.
    CreateProfile,
    /// Create the quota `crucible_sql_quota`.
    CreateQuota,
    /// Grant the role column-level `SELECT` on a table's SQL-readable columns.
    GrantColumns(TableId),
    /// Create the static, role-wide policy on a table in one form.
    StaticPolicy(TableId, PolicyForm),
    /// Create the curated views in `crucible_sql` and grant the role `SELECT` on that database.
    CuratedViews,
    /// Provision the two probe identities for the reserved probe project ids.
    ProbeIdentities,
}

/// The ordered actions of access step A2.
pub fn access_workspace_shape() -> Vec<WorkspaceAction> {
    let readable = || {
        TABLES
            .iter()
            .filter(|def| def.sql_readable)
            .map(|def| def.id)
    };
    let mut actions = vec![
        WorkspaceAction::VerifyServicePolicies,
        WorkspaceAction::CreateRole,
        WorkspaceAction::CreateProfile,
        WorkspaceAction::CreateQuota,
    ];
    actions.extend(readable().map(WorkspaceAction::GrantColumns));
    for form in [PolicyForm::Permissive, PolicyForm::Restrictive] {
        actions.extend(readable().map(|id| WorkspaceAction::StaticPolicy(id, form)));
    }
    actions.push(WorkspaceAction::CuratedViews);
    actions.push(WorkspaceAction::ProbeIdentities);
    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::{PasswordHash, ProfileCaps, ServiceIdentity, service_policy_name};
    use crate::ddl::Ident;

    fn params() -> AccessParams {
        let hash = |c: &str| PasswordHash::new(&c.repeat(64)).unwrap();
        let caps = ProfileCaps {
            max_execution_time_secs: 300,
            max_memory_usage: 8 << 30,
            max_rows_to_read: None,
            max_threads: 8,
        };
        AccessParams {
            admin_user: Ident::new("crucible_admin").unwrap(),
            ingest: hash("1"),
            read_ui: hash("2"),
            read_agent: hash("3"),
            maint: hash("4"),
            read_ui_caps: caps,
            read_agent_caps: ProfileCaps {
                max_rows_to_read: Some(100_000_000),
                ..caps
            },
        }
    }

    fn variants() -> [Variant; 3] {
        [
            Variant::SingleNode,
            Variant::Clustered {
                cluster: Ident::new("crucible").unwrap(),
            },
            Variant::Cloud,
        ]
    }

    #[test]
    fn the_service_step_precedes_every_workspace_step() {
        let ids: Vec<&str> = LEDGER_ORDER.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            ids,
            [
                SCHEMA_BASE,
                ACCESS_SERVICE,
                ACCESS_WORKSPACE,
                SCHEMA_SPAN_USAGE_AGGREGATE,
                SCHEMA_MCP_TOOL_ROLLUP_HOURLY,
                SCHEMA_TRACE_HEADS_SERVICE_NAME,
                SCHEMA_SPAN_STATUS_MESSAGE_INDEX,
            ]
        );
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, ids, "ids sort in ledger order");
        assert_eq!(
            access_workspace_shape().first(),
            Some(&WorkspaceAction::VerifyServicePolicies)
        );
        for variant in variants() {
            assert_eq!(schema_base(&variant, Granularity::Day).id, SCHEMA_BASE);
            let a1 = access_service(&variant, &params());
            assert_eq!((a1.id, a1.kind), (ACCESS_SERVICE, StepKind::Access));
        }
    }

    #[test]
    fn every_statement_is_idempotent() {
        for variant in variants() {
            let schema = schema_base(&variant, Granularity::Week);
            assert_eq!(schema.statements.len(), 2 + TABLES.len());
            let access = access_service(&variant, &params());
            let column = schema_span_usage_aggregate(&variant);
            assert_eq!(column.statements.len(), 1);
            let hourly = schema_mcp_tool_rollup_hourly(&variant, &params().admin_user);
            // The statements after the first four of the hourly step are the guarded copy (see its own test).
            let (hourly_ddl, _) = hourly.statements.split_at(4);
            let service = schema_trace_heads_service_name(&variant);
            let status = schema_span_status_message_index(&variant);
            for statement in schema
                .statements
                .iter()
                .chain(&access.statements)
                .chain(&column.statements)
                .chain(hourly_ddl)
                .chain(&service.statements)
                .chain(&status.statements)
            {
                assert!(
                    statement.starts_with("GRANT") || statement.contains(" IF NOT EXISTS "),
                    "{statement}"
                );
                assert!(!statement.contains(';'));
                let clustered = matches!(variant, Variant::Clustered { .. });
                assert_eq!(statement.contains(" ON CLUSTER crucible"), clustered);
            }
        }
    }

    /// The step adds the column after `row_digest`, with the type and codec the table definition gives it, so a
    /// table the step migrated has the shape of a table the base schema creates.
    #[test]
    fn the_usage_aggregate_step_adds_the_column_after_the_row_digest() {
        let def = table(TableId::SpanCore);
        let at = def
            .columns
            .iter()
            .position(|c| c.name == "usage_aggregate")
            .unwrap();
        assert_eq!(def.columns[at - 1].name, "row_digest");
        let column = &def.columns[at];
        let step = schema_span_usage_aggregate(&Variant::SingleNode);
        assert_eq!(
            (step.id, step.kind),
            ("0004_span_usage_aggregate", StepKind::Schema)
        );
        assert_eq!(
            step.statements,
            [format!(
                "ALTER TABLE crucible.span_core ADD COLUMN IF NOT EXISTS `usage_aggregate` {} CODEC({}) AFTER `row_digest`",
                column.ty, column.codec
            )]
        );
        let base = schema_base(&Variant::SingleNode, Granularity::Day);
        assert!(
            base.statements
                .iter()
                .any(|s| s.contains("`usage_aggregate`"))
        );
    }

    /// ` ON CLUSTER <cluster>` on the clustered variant, empty otherwise.
    fn on_cluster(variant: &Variant) -> String {
        match variant {
            Variant::Clustered { cluster } => format!(" ON CLUSTER {cluster}"),
            Variant::SingleNode | Variant::Cloud => String::new(),
        }
    }

    /// The base schema's `CREATE TABLE` of a table on a variant.
    fn base_create(variant: &Variant, id: TableId) -> String {
        let head = format!(
            "CREATE TABLE IF NOT EXISTS crucible.{}{}\n",
            table(id).name(),
            on_cluster(variant)
        );
        schema_base(variant, Granularity::Day)
            .statements
            .into_iter()
            .find(|s| s.starts_with(&head))
            .unwrap()
    }

    /// Step 0006 adds `trace_heads.service_name` after `version` and its set index after the environment's, with
    /// the type, codec and index the table definition gives them, so a table the step migrated has the shape of a
    /// table the base schema creates. It holds object statements only.
    #[test]
    fn the_service_name_step_adds_the_column_and_its_index() {
        let column = table(TableId::TraceHeads).column("service_name").unwrap();
        for variant in variants() {
            let on = on_cluster(&variant);
            let step = schema_trace_heads_service_name(&variant);
            assert_eq!(
                (step.id, step.kind),
                ("0006_trace_heads_service_name", StepKind::Schema)
            );
            assert_eq!(step.settings, variant.ddl_settings());
            assert_eq!(
                step.statements,
                [
                    format!(
                        "ALTER TABLE crucible.trace_heads{on} ADD COLUMN IF NOT EXISTS `service_name` \
                         LowCardinality(String) CODEC({}) AFTER `version`",
                        column.codec
                    ),
                    format!(
                        "ALTER TABLE crucible.trace_heads{on} ADD INDEX IF NOT EXISTS idx_service_name service_name \
                         TYPE set(100) GRANULARITY 1 AFTER idx_environment"
                    ),
                ]
            );
            let create = base_create(&variant, TableId::TraceHeads);
            assert!(
                create.contains(
                    "`version` String CODEC(ZSTD(1)),\n    `service_name` LowCardinality(String) CODEC(ZSTD(1)),"
                ),
                "{create}"
            );
            assert!(
                create.contains(
                    "INDEX idx_environment environment TYPE set(100) GRANULARITY 1,\n    INDEX idx_service_name \
                     service_name TYPE set(100) GRANULARITY 1,"
                ),
                "{create}"
            );
        }
    }

    /// Step 0007 adds the text index on `span_core.status_message` after the name's, with the tokenizer and the
    /// preprocessor the table definition gives it. It holds that object statement only and builds the index of no
    /// part written before it.
    #[test]
    fn the_status_message_step_adds_its_text_index() {
        for variant in variants() {
            let on = on_cluster(&variant);
            let step = schema_span_status_message_index(&variant);
            assert_eq!(
                (step.id, step.kind),
                ("0007_span_status_message_index", StepKind::Schema)
            );
            assert_eq!(step.settings, variant.ddl_settings());
            assert_eq!(
                step.statements,
                [format!(
                    "ALTER TABLE crucible.span_core{on} ADD INDEX IF NOT EXISTS idx_status_message status_message \
                     TYPE text(tokenizer = splitByNonAlpha, preprocessor = lower(status_message)) GRANULARITY \
                     100000000 AFTER idx_name"
                )]
            );
            let create = base_create(&variant, TableId::SpanCore);
            assert!(
                create.contains(
                    "INDEX idx_name name TYPE text(tokenizer = ngrams(3), preprocessor = lower(name)) GRANULARITY \
                     100000000,\n    INDEX idx_status_message status_message TYPE text(tokenizer = \
                     splitByNonAlpha, preprocessor = lower(status_message)) GRANULARITY 100000000,"
                ),
                "{create}"
            );
        }
    }

    /// The hourly step creates the tier with its grants and service policy, then copies the minute rollup once:
    /// every data statement is guarded by the record of a finished copy, so the step changes nothing when it runs
    /// again, and a copy that stopped part-way is refused with the fix.
    #[test]
    fn the_hourly_step_copies_the_minute_rollup_once() {
        let admin = params().admin_user;
        for variant in variants() {
            let step = schema_mcp_tool_rollup_hourly(&variant, &admin);
            assert_eq!(
                (step.id, step.kind),
                ("0005_mcp_tool_rollup_hourly", StepKind::Schema)
            );
            assert!(step.settings.starts_with(variant.ddl_settings()));
            assert!(step.settings.ends_with(&COPY_SETTINGS));
            let tier = table(TableId::McpToolRollupHourly);
            let [create, ingest, maint, policy, refuse, started, copy, done] =
                step.statements.as_slice()
            else {
                panic!("{:#?}", step.statements);
            };
            assert_eq!(*create, create_table(tier, &variant, Granularity::Week));
            assert_eq!(*create, create_table(tier, &variant, Granularity::Day));
            assert!(ingest.starts_with("GRANT") && ingest.ends_with("TO crucible_ingest"));
            assert!(maint.contains("ALTER UPDATE(_row_exists) ON crucible.mcp_tool_rollup_hourly"));
            assert_eq!(*policy, service_policy(tier.id, &variant, &admin));
            let unfinished = copy_unfinished(tier);
            assert!(refuse.starts_with("SELECT throwIf(") && refuse.contains("TRUNCATE TABLE"));
            assert!(refuse.contains(
                "KILL QUERY WHERE query LIKE \\'INSERT INTO crucible.mcp_tool_rollup_hourly%\\' SYNC"
            ));
            for guarded in [refuse, started, copy, done] {
                assert!(guarded.contains(&unfinished), "{guarded}");
                assert!(!guarded.contains(" ON CLUSTER "));
            }
            let columns: Vec<&str> = tier.columns.iter().map(|c| c.name).collect();
            let insert = format!(
                "INSERT INTO crucible.mcp_tool_rollup_hourly ({}) SELECT ",
                columns.join(", ")
            );
            assert!(copy.starts_with(&insert), "{copy}");
            for expected in [
                "toStartOfHour(minute) AS copied_hour",
                "sum(count)",
                "sumMap(dur_hist)",
                "sumMap(semconv_hist)",
                "max(last_seen)",
                "max(marker_at)",
                " FROM crucible.mcp_tool_rollup WHERE ",
                "GROUP BY project_id, side, copied_hour, server_name, deploy_id, capture_source, era, method, \
                 target_name, client_name, error_class, caller_fault, copied_marker_epoch, copied_marker_batch_seq",
            ] {
                assert!(copy.contains(expected), "{expected} in {copy}");
            }
            assert!(started.contains("SELECT toUUID('00000000-0000-0000-0000-000000000000'), toUUID('00000000-0000-7000-8000-000000000002'), now()"));
            assert!(done.contains("SELECT toUUID('00000000-0000-0000-0000-000000000000'), toUUID('00000000-0000-7000-8000-000000000001'), now()"));
        }
        assert_eq!(
            HOURLY_COPY_DONE.to_string(),
            "00000000-0000-7000-8000-000000000001"
        );
        assert_eq!(
            HOURLY_COPY_STARTED.to_string(),
            "00000000-0000-7000-8000-000000000002"
        );
    }

    /// On a cluster the probe, the maintenance reads and the verification of a delete read every replica with
    /// `clusterAllReplicas`: the clustered A1 grants the remote source to the identities that run them and the
    /// cluster's definition to the two that count its replicas. Other variants grant neither.
    #[test]
    fn only_the_clustered_service_step_grants_reads_of_every_replica() {
        for variant in variants() {
            let a1 = access_service(&variant, &params());
            let has = |grant: &str| a1.statements.iter().any(|s| s.ends_with(grant));
            let clustered = matches!(variant, Variant::Clustered { .. });
            assert_eq!(
                has(" REMOTE ON *.* TO crucible_ingest, crucible_read_ui, crucible_maint"),
                clustered,
                "{variant:?}"
            );
            assert_eq!(
                has(" SELECT ON system.clusters TO crucible_ingest, crucible_maint"),
                clustered,
                "{variant:?}"
            );
        }
    }

    #[test]
    fn a1_creates_identities_before_policies_and_covers_every_table() {
        let a1 = access_service(&Variant::SingleNode, &params());
        let position = |needle: &str| {
            a1.statements
                .iter()
                .position(|s| s.starts_with(needle))
                .unwrap_or_else(|| panic!("{needle}"))
        };
        let first_policy = position("CREATE ROW POLICY");
        for identity in ServiceIdentity::GENERATED {
            let user = position(&format!("CREATE USER IF NOT EXISTS {} ", identity.name()));
            let profile = position(&format!(
                "CREATE SETTINGS PROFILE IF NOT EXISTS {}",
                identity.profile().unwrap()
            ));
            assert!(profile < user && user < first_policy);
        }
        assert!(
            !a1.statements
                .iter()
                .any(|s| s.contains("USER IF NOT EXISTS crucible_admin"))
        );
        for def in &TABLES {
            let policy = format!(
                "CREATE ROW POLICY IF NOT EXISTS {} ON crucible.{} AS PERMISSIVE FOR SELECT USING 1 TO \
                 crucible_admin, crucible_ingest, crucible_read_ui, crucible_read_agent, crucible_maint",
                service_policy_name(def.id),
                def.name()
            );
            assert!(a1.statements.contains(&policy), "{policy}");
        }
        let policies = a1
            .statements
            .iter()
            .filter(|s| s.starts_with("CREATE ROW POLICY"))
            .count();
        assert_eq!(policies, TABLES.len());
    }

    #[test]
    fn ingest_reads_probe_columns_only_and_never_touches_the_sql_probe() {
        let a1 = access_service(&Variant::SingleNode, &params());
        let ingest: Vec<&String> = a1
            .statements
            .iter()
            .filter(|s| s.ends_with(" TO crucible_ingest"))
            .collect();
        assert_eq!(ingest.len(), TABLES.len() - 1);
        assert!(ingest.iter().all(|s| !s.contains("crucible.sql_probe ")));
        assert!(ingest.contains(&&"GRANT INSERT, SELECT(project_id, wal_epoch, batch_seq, _partition_id) ON crucible.span_core TO crucible_ingest".to_owned()));
        assert!(ingest.contains(&&"GRANT INSERT, SELECT(project_id, marker_epoch, marker_batch_seq, _partition_id) ON crucible.trace_stats TO crucible_ingest".to_owned()));
        assert!(ingest.contains(&&"GRANT INSERT, SELECT(id, wal_epoch, batch_seq) ON crucible.dedup_selftest TO crucible_ingest".to_owned()));
    }

    #[test]
    fn the_workspace_shape_covers_every_sql_readable_table_in_both_forms() {
        let shape = access_workspace_shape();
        for def in &TABLES {
            let readable = def.sql_readable;
            assert_eq!(
                readable,
                !matches!(
                    def.id,
                    TableId::DedupSelftest | TableId::McpToolRollupHourly
                )
            );
            assert_eq!(
                shape.contains(&WorkspaceAction::GrantColumns(def.id)),
                readable
            );
            for form in [PolicyForm::Permissive, PolicyForm::Restrictive] {
                assert_eq!(
                    shape.contains(&WorkspaceAction::StaticPolicy(def.id, form)),
                    readable
                );
            }
        }
    }

    /// Every step of this version in ledger order, rendered for `variant`.
    fn release(variant: &Variant) -> Vec<MigrationStep> {
        let hash = |c: &str| PasswordHash::new(&c.repeat(64)).unwrap();
        let workspace = crate::workspace::WorkspaceParams {
            admin_user: params().admin_user,
            profile: crate::workspace::SqlProfile::default(),
            statements_per_hour: 1_800,
            probe: [hash("a"), hash("b")],
        };
        vec![
            schema_base(variant, Granularity::Day),
            access_service(variant, &params()),
            crate::workspace::access_workspace(variant, &workspace),
            schema_span_usage_aggregate(variant),
            schema_mcp_tool_rollup_hourly(variant, &params().admin_user),
            schema_trace_heads_service_name(variant),
            schema_span_status_message_index(variant),
        ]
    }

    /// On the clustered rendering, the statements that build each replica's objects are exactly those that carry
    /// `ON CLUSTER`, each once, in the step's order. The rest are data statements: the check and the two canaries of
    /// access step A2, the four guarded statements of step 0005 and none in the other steps; the tables they read
    /// are the step's guard tables, which are named exactly when the step has a data statement.
    #[test]
    fn the_clustered_objects_of_each_step_are_its_on_cluster_statements() {
        let steps = release(&variants()[1]);
        let ids: Vec<&str> = steps.iter().map(|step| step.id).collect();
        let order: Vec<&str> = LEDGER_ORDER.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, order);
        for step in &steps {
            let objects = step.replica_objects();
            let carrying: Vec<&str> = step
                .statements
                .iter()
                .map(String::as_str)
                .filter(|statement| statement.contains(" ON CLUSTER crucible"))
                .collect();
            assert_eq!(objects, carrying, "{}", step.id);
            for statement in &objects {
                assert_eq!(
                    statement.matches(" ON CLUSTER crucible").count(),
                    1,
                    "{statement}"
                );
            }
            let data: Vec<&str> = step
                .statements
                .iter()
                .map(String::as_str)
                .filter(|statement| !objects.contains(statement))
                .collect();
            for statement in &data {
                assert!(
                    statement.starts_with("SELECT throwIf(")
                        || statement.starts_with("INSERT INTO"),
                    "{statement}"
                );
            }
            let expected = match step.id {
                ACCESS_WORKSPACE => 3,
                SCHEMA_MCP_TOOL_ROLLUP_HOURLY => 4,
                _ => 0,
            };
            assert_eq!(data.len(), expected, "{}", step.id);
            let guards = guard_tables(step.id);
            assert_eq!(guards.is_empty(), data.is_empty(), "{}", step.id);
            for id in guards {
                let table = format!("{DATABASE}.{}", table(*id).name());
                assert!(
                    data.iter().any(|statement| statement.contains(&table)),
                    "no data statement of {} reads {table}",
                    step.id
                );
            }
        }
        assert_eq!(guard_tables(ACCESS_WORKSPACE), [TableId::SqlProbe]);
        assert_eq!(
            guard_tables(SCHEMA_MCP_TOOL_ROLLUP_HOURLY),
            [TableId::McpToolRollupHourly, TableId::McpToolRollup]
        );
    }

    /// Without its `ON CLUSTER` clause a statement is what the single-server rendering gives wherever the two
    /// differ in that clause alone: access step A2 and the steps that add a column or an index. A statement without
    /// the clause comes back as it is.
    #[test]
    fn a_statement_on_this_replica_loses_its_on_cluster_clause_and_nothing_else() {
        let cluster = Ident::new("crucible").unwrap();
        let clustered = release(&variants()[1]);
        let single = release(&Variant::SingleNode);
        for (clustered, single) in clustered.iter().zip(&single) {
            let alone: Vec<String> = clustered
                .statements
                .iter()
                .map(|statement| on_this_replica(statement, &cluster))
                .collect();
            for statement in &alone {
                assert!(!statement.contains(" ON CLUSTER "), "{statement}");
            }
            if [
                ACCESS_WORKSPACE,
                SCHEMA_SPAN_USAGE_AGGREGATE,
                SCHEMA_TRACE_HEADS_SERVICE_NAME,
                SCHEMA_SPAN_STATUS_MESSAGE_INDEX,
            ]
            .contains(&clustered.id)
            {
                assert_eq!(alone, single.statements, "{}", clustered.id);
            }
        }
        // The clustered base schema keeps its replicated engines on the one replica.
        let span_core = on_this_replica(
            &create_table(table(TableId::SpanCore), &variants()[1], Granularity::Day),
            &cluster,
        );
        assert!(span_core.starts_with("CREATE TABLE IF NOT EXISTS crucible.span_core\n("));
        assert!(span_core.contains("ENGINE = ReplicatedMergeTree('/clickhouse/tables/{shard}/{database}/{table}', '{replica}')"));
    }

    proptest::proptest! {
        /// The clause is removed wherever it sits, and only it.
        #[test]
        fn on_this_replica_removes_the_clause_wherever_it_sits(
            head in "[A-Za-z_ .()]{0,40}",
            tail in "[A-Za-z_ .()]{0,40}",
        ) {
            let cluster = Ident::new("crucible").unwrap();
            proptest::prop_assume!(!head.contains(" ON CLUSTER ") && !tail.contains(" ON CLUSTER "));
            let statement = format!("{head} ON CLUSTER crucible{tail}");
            proptest::prop_assert_eq!(on_this_replica(&statement, &cluster), format!("{head}{tail}"));
            proptest::prop_assert_eq!(on_this_replica(&format!("{head}{tail}"), &cluster), format!("{head}{tail}"));
        }
    }
}
