//! A node in miniature: a WAL log, stage B feeding the recent index, a shipper landing frames in the fake store,
//! and the query service over both.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use crucible_auth::test_support::scope;
use crucible_env::{Clock, Instant, StoreFlavour, Stores};
use crucible_plan::{Caller, Value};
use crucible_query::{QueryService, ReadContext};
use crucible_recent::test_support::{FakeWal, ManualClock};
use crucible_recent::{
    ENTRY_BYTES, Frame, RecentConfig, RecentIndex, RecentWriter, SpanEntry, SpanSummary, WalLocator,
};
use crucible_records::{
    CostSource, HeadKind, Level, Lsn, NO_HEAD_START, NanoUsd, ObservationType, Pick, ProjectId,
    ProjectScope, SpanId, StatusCode, TableId, Timestamp, TraceId, WalEpoch,
};
use crucible_schema::RetentionSettings;

use crate::store::{FakeStore, stored_row};

/// 2026-11-17T09:30:00Z, the wall clock at the start of every test.
pub const NOW: Timestamp = Timestamp::from_micros(1_794_907_800_000_000);
pub const DAY: i64 = 86_400_000_000;
pub const GRACE: Duration = Duration::from_secs(2);
/// The epoch of the node's WAL.
pub const EPOCH: WalEpoch = WalEpoch::from_bytes([0xe0; 16]);

pub fn project(n: u8) -> ProjectId {
    ProjectId::from_bytes([n; 16])
}

pub fn scoped(n: u8) -> ProjectScope {
    scope(project(n)).unwrap()
}

/// A session read of project `n` that keeps its data forever.
pub fn ctx(n: u8) -> ReadContext {
    ReadContext::new(scoped(n), RetentionSettings::default(), Caller::Session)
}

pub fn trace(n: u64) -> TraceId {
    let mut bytes = [0xa5; 16];
    bytes[8..].copy_from_slice(&n.to_be_bytes());
    TraceId::from_bytes(bytes)
}

pub fn span_id(n: u64) -> SpanId {
    SpanId::from_bytes(n.to_be_bytes())
}

/// A span of project 1: `id` in `trace`, starting `offset` microseconds before [`NOW`].
pub fn span(trace_n: u64, id: u64, parent: u64, start: Timestamp) -> SpanEntry {
    let is_root = parent == 0;
    SpanEntry {
        project_id: project(1),
        summary: SpanSummary {
            trace_id: trace(trace_n),
            span_id: span_id(id),
            parent_span_id: span_id(parent),
            is_root,
            start_time: start,
            end_time: start.saturating_add_micros(1_000),
            observation_type: ObservationType::Span,
            level: Level::Default,
            status_code: StatusCode::Ok,
            name: Arc::from(format!("span-{id}")),
            trace_name: Arc::from(""),
            user_id: Arc::from(""),
            session_id: Arc::from(""),
            model: Arc::from(""),
            // What the normalizer gives a span that names no environment (contract 3.1).
            environment: Arc::from("default"),
            total_cost_nusd: NanoUsd::from_nanos(7),
            input_tokens: 1,
            output_tokens: 2,
            total_tokens: 3,
            usage_aggregate: false,
        },
        head: is_root.then_some(HeadKind::Root),
        locator: WalLocator {
            segment: 1,
            offset: id,
            ordinal: 0,
        },
    }
}

fn bytes(id: impl AsRef<[u8]>) -> Value {
    Value::Bytes(id.as_ref().to_vec())
}

pub fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}

/// A failed generation of project 1 that named only the request model, as [`span`] makes it, whose `span_core`
/// row holds what the recent index does not keep: the status message "disk quota exceeded", a cost calculated
/// from the price table, the requested model "gpt-4o-mini", the provider "openai", the finish reason "stop", the
/// prompt "support-triage" version 3, the version "2.1.0", a first token 120 ms after the start, and the service
/// "go-orders-service" 1.4.2.
pub fn failed_generation(
    world: &mut World,
    trace_n: u64,
    id: u64,
    parent: u64,
    start: Timestamp,
) -> SpanEntry {
    let mut entry = span(trace_n, id, parent, start);
    entry.summary.observation_type = ObservationType::Generation;
    entry.summary.status_code = StatusCode::Error;
    entry.summary.level = Level::Error;
    world.set_stored_columns(
        &entry,
        vec![
            ("status_message", text("disk quota exceeded")),
            ("cost_source", Value::Enum(CostSource::Calculated.value())),
            ("model_requested", text("gpt-4o-mini")),
            ("provider", text("openai")),
            ("finish_reasons", Value::Array(vec![text("stop")])),
            ("prompt_name", text("support-triage")),
            ("prompt_version", text("3")),
            ("version", text("2.1.0")),
            (
                "completion_start_time",
                Value::Time(start.saturating_add_micros(120_000)),
            ),
            ("service_name", text("go-orders-service")),
            ("service_version", text("1.4.2")),
        ],
    );
    entry
}

/// The `span_core` row of a span.
pub fn span_core_row(entry: &SpanEntry, lsn: Lsn, received_at: Timestamp) -> Vec<Value> {
    let s = &entry.summary;
    stored_row(
        TableId::SpanCore,
        &[
            ("project_id", Value::Uuid(entry.project_id.uuid())),
            ("start_minute", Value::Time(s.start_time.floor_minute())),
            (
                "trace_hash",
                Value::UInt(u64::from(s.trace_id.trace_hash())),
            ),
            ("start_time", Value::Time(s.start_time)),
            ("end_time", Value::Time(s.end_time)),
            ("span_id", bytes(s.span_id.as_bytes())),
            ("parent_span_id", bytes(s.parent_span_id.as_bytes())),
            ("trace_id", bytes(s.trace_id.as_bytes())),
            ("is_root", Value::UInt(u64::from(s.is_root))),
            ("status_code", Value::Enum(s.status_code.value())),
            ("observation_type", Value::Enum(s.observation_type.value())),
            ("level", Value::Enum(s.level.value())),
            ("name", text(&s.name)),
            ("trace_name", text(&s.trace_name)),
            ("user_id", text(&s.user_id)),
            ("session_id", text(&s.session_id)),
            ("model_response", text(&s.model)),
            ("environment", text(&s.environment)),
            ("input_tokens", Value::UInt(s.input_tokens)),
            ("output_tokens", Value::UInt(s.output_tokens)),
            ("total_tokens", Value::UInt(s.total_tokens)),
            ("total_cost_nusd", Value::Int(s.total_cost_nusd.nanos())),
            ("usage_aggregate", Value::UInt(u64::from(s.usage_aggregate))),
            // A column only the store has: the index keeps no preview.
            ("input_preview", text("preview")),
            ("lsn", Value::UInt(lsn.get())),
            ("received_at", Value::Time(received_at)),
        ],
    )
}

/// Sets `columns` of a `span_core` row: the columns that only the store keeps.
fn set_core_columns(row: &mut [Value], columns: &[(&str, Value)]) {
    let def = crucible_schema::table(TableId::SpanCore);
    for (name, value) in columns {
        let at = def
            .columns
            .iter()
            .position(|column| column.name == *name)
            .unwrap_or_else(|| panic!("span_core has no column {name}"));
        assert!(value.fits(&def.columns[at].ty), "span_core.{name}");
        row[at] = value.clone();
    }
}

/// Gives a `trace_heads` row the service among its head span's stored columns, which the shipper copies from the
/// span (contract 3.9).
fn set_head_service(row: &mut [Value], columns: &[(&str, Value)]) {
    if let Some((_, service)) = columns.iter().find(|(name, _)| *name == "service_name") {
        let at = crucible_schema::table(TableId::TraceHeads)
            .columns
            .iter()
            .position(|column| column.name == "service_name")
            .unwrap_or_else(|| panic!("trace_heads has no column service_name"));
        row[at] = service.clone();
    }
}

/// The `trace_heads` row of a head span.
pub fn trace_head_row(
    entry: &SpanEntry,
    kind: HeadKind,
    lsn: Lsn,
    received_at: Timestamp,
) -> Vec<Value> {
    let s = &entry.summary;
    stored_row(
        TableId::TraceHeads,
        &[
            ("project_id", Value::Uuid(entry.project_id.uuid())),
            ("start_time", Value::Time(s.start_time)),
            (
                "trace_hash",
                Value::UInt(u64::from(s.trace_id.trace_hash())),
            ),
            ("trace_id", bytes(s.trace_id.as_bytes())),
            ("span_id", bytes(s.span_id.as_bytes())),
            ("head_kind", Value::Enum(kind.value())),
            ("end_time", Value::Time(s.end_time)),
            ("name", text(&s.name)),
            ("level", Value::Enum(s.level.value())),
            ("status_code", Value::Enum(s.status_code.value())),
            ("user_id", text(&s.user_id)),
            ("session_id", text(&s.session_id)),
            ("environment", text(&s.environment)),
            ("wal_epoch", Value::Uuid(EPOCH.uuid())),
            ("lsn", Value::UInt(lsn.get())),
            ("received_at", Value::Time(received_at)),
        ],
    )
}

/// The `trace_heads` row of a root span sent with the ingest `tags`.
pub fn tagged_head_row(
    entry: &SpanEntry,
    tags: &[&str],
    lsn: Lsn,
    received_at: Timestamp,
) -> Vec<Value> {
    let mut row = trace_head_row(entry, HeadKind::Root, lsn, received_at);
    let at = crucible_schema::table(TableId::TraceHeads)
        .columns
        .iter()
        .position(|column| column.name == "tags")
        .unwrap();
    row[at] = Value::Array(tags.iter().map(|tag| text(tag)).collect());
    row
}

/// The `trace_stats` partials of one frame: one row per (trace, day), as the shipper writes them.
pub fn trace_stats_rows(spans: &[SpanEntry], lsn: Lsn) -> Vec<Vec<Value>> {
    let mut groups: BTreeMap<(ProjectId, TraceId, i64), Vec<&SpanEntry>> = BTreeMap::new();
    for entry in spans {
        let s = &entry.summary;
        let key = (entry.project_id, s.trace_id, s.start_time.day_number());
        groups.entry(key).or_default().push(entry);
    }
    groups
        .into_iter()
        .map(|((project_id, trace_id, _), members)| {
            let summaries = || members.iter().map(|entry| &entry.summary);
            // Token and cost sums leave out the usage aggregates (the sums rule of contract 3.1).
            let counted = || summaries().filter(|s| !s.usage_aggregate);
            let pick = |value: fn(&SpanSummary) -> &str| {
                let merged = summaries()
                    .map(|s| Pick::new(s.is_root, s.end_time, s.span_id, value(s)))
                    .max()
                    .unwrap();
                Value::string(merged.as_bytes().to_vec())
            };
            let heads = members.iter().filter(|entry| entry.head.is_some());
            let first = summaries().map(|s| s.start_time).min().unwrap();
            stored_row(
                TableId::TraceStats,
                &[
                    ("project_id", Value::Uuid(project_id.uuid())),
                    ("trace_id", bytes(trace_id.as_bytes())),
                    ("row_day", Value::Date(first.date())),
                    ("marker_batch_seq", Value::UInt(lsn.get())),
                    ("min_start", Value::Time(first)),
                    (
                        "max_end",
                        Value::Time(summaries().map(|s| s.end_time).max().unwrap()),
                    ),
                    (
                        "has_root",
                        Value::UInt(u64::from(summaries().any(|s| s.is_root))),
                    ),
                    (
                        "min_head_start",
                        Value::Time(
                            heads
                                .map(|e| e.summary.start_time)
                                .min()
                                .unwrap_or(NO_HEAD_START),
                        ),
                    ),
                    ("span_count", Value::UInt(members.len() as u64)),
                    (
                        "error_count",
                        Value::UInt(
                            summaries()
                                .filter(|s| {
                                    s.level == Level::Error || s.status_code == StatusCode::Error
                                })
                                .count() as u64,
                        ),
                    ),
                    (
                        "total_cost_nusd",
                        Value::Int(counted().map(|s| s.total_cost_nusd.nanos()).sum()),
                    ),
                    (
                        "input_tokens",
                        Value::UInt(counted().map(|s| s.input_tokens).sum()),
                    ),
                    (
                        "output_tokens",
                        Value::UInt(counted().map(|s| s.output_tokens).sum()),
                    ),
                    (
                        "total_tokens",
                        Value::UInt(counted().map(|s| s.total_tokens).sum()),
                    ),
                    ("trace_name_pick", pick(|s| &s.trace_name)),
                    ("user_id_pick", pick(|s| &s.user_id)),
                    ("session_id_pick", pick(|s| &s.session_id)),
                ],
            )
        })
        .collect()
}

/// The `session_rollup` or `user_rollup` partials of one frame: one row per (day, id) of the spans that name
/// an id, as the shipper writes them (contract 3.10). `id` reads the session or the user of a span.
pub fn rollup_rows(
    table_id: TableId,
    spans: &[SpanEntry],
    lsn: Lsn,
    id: fn(&SpanSummary) -> &str,
) -> Vec<Vec<Value>> {
    let mut groups: BTreeMap<(ProjectId, i64, String), Vec<&SpanSummary>> = BTreeMap::new();
    for entry in spans {
        let s = &entry.summary;
        if !id(s).is_empty() {
            let key = (
                entry.project_id,
                s.start_time.day_number(),
                id(s).to_owned(),
            );
            groups.entry(key).or_default().push(s);
        }
    }
    let column = if table_id == TableId::SessionRollup {
        "session_id"
    } else {
        "user_id"
    };
    groups
        .into_iter()
        .map(|((project_id, _, key), members)| {
            let sum = |f: &dyn Fn(&SpanSummary) -> u64| members.iter().map(|s| f(s)).sum::<u64>();
            // Token and cost sums leave out the usage aggregates (the sums rule of contract 3.1).
            let counted =
                |f: fn(&SpanSummary) -> u64| sum(&|s| if s.usage_aggregate { 0 } else { f(s) });
            let mut cells = vec![
                ("project_id", Value::Uuid(project_id.uuid())),
                ("day", Value::Date(members[0].start_time.date())),
                (column, text(&key)),
                ("marker_batch_seq", Value::UInt(lsn.get())),
                (
                    "first_seen",
                    Value::Time(members.iter().map(|s| s.start_time).min().unwrap()),
                ),
                (
                    "last_seen",
                    Value::Time(members.iter().map(|s| s.end_time).max().unwrap()),
                ),
                ("trace_count", Value::UInt(sum(&|s| u64::from(s.is_root)))),
                ("span_count", Value::UInt(members.len() as u64)),
                (
                    "error_count",
                    Value::UInt(sum(&|s| {
                        u64::from(s.level == Level::Error || s.status_code == StatusCode::Error)
                    })),
                ),
                ("input_tokens", Value::UInt(counted(|s| s.input_tokens))),
                ("output_tokens", Value::UInt(counted(|s| s.output_tokens))),
                ("total_tokens", Value::UInt(counted(|s| s.total_tokens))),
                (
                    "total_cost_nusd",
                    Value::Int(
                        members
                            .iter()
                            .filter(|s| !s.usage_aggregate)
                            .map(|s| s.total_cost_nusd.nanos())
                            .sum(),
                    ),
                ),
            ];
            if table_id == TableId::SessionRollup {
                let users: std::collections::BTreeSet<&str> = members
                    .iter()
                    .filter(|s| !s.user_id.is_empty())
                    .map(|s| &*s.user_id)
                    .collect();
                let users = users.into_iter().map(text).collect();
                cells.push(("user_ids", Value::Array(users)));
            }
            stored_row(table_id, &cells)
        })
        .collect()
}

fn session_of(s: &SpanSummary) -> &str {
    &s.session_id
}

fn user_of(s: &SpanSummary) -> &str {
    &s.user_id
}

/// The `span_payload` row of a span with this input and these `metadata_kv` entries, as the shipper writes
/// it, with the span's user and session; every other payload field is empty.
pub fn span_payload_row(
    entry: &SpanEntry,
    lsn: Lsn,
    received_at: Timestamp,
    input: &str,
    metadata: &[&str],
) -> Vec<Value> {
    let s = &entry.summary;
    stored_row(
        TableId::SpanPayload,
        &[
            ("project_id", Value::Uuid(entry.project_id.uuid())),
            ("start_minute", Value::Time(s.start_time.floor_minute())),
            (
                "trace_hash",
                Value::UInt(u64::from(s.trace_id.trace_hash())),
            ),
            ("span_id", bytes(s.span_id.as_bytes())),
            ("trace_id", bytes(s.trace_id.as_bytes())),
            ("start_time", Value::Time(s.start_time)),
            ("user_id", text(&s.user_id)),
            ("session_id", text(&s.session_id)),
            ("input", text(input)),
            (
                "metadata_kv",
                Value::Array(metadata.iter().map(|item| text(item)).collect()),
            ),
            ("lsn", Value::UInt(lsn.get())),
            ("received_at", Value::Time(received_at)),
        ],
    )
}

/// One accepted frame of the WAL.
#[derive(Clone, Debug)]
struct Logged {
    frame: Frame,
    at: Instant,
}

pub struct World {
    pub clock: ManualClock,
    pub wal: FakeWal,
    pub store: Arc<FakeStore>,
    pub index: Arc<RecentIndex>,
    pub writer: RecentWriter,
    pub service: QueryService,
    config: RecentConfig,
    log: Vec<Logged>,
    watermark: Lsn,
    next: u64,
    /// Columns of `span_core` that the recent index does not keep, by span: `ship` writes them into its row.
    stored_columns: BTreeMap<(TraceId, SpanId), Vec<(&'static str, Value)>>,
}

impl World {
    /// A node whose recent index holds about `entries` entries.
    pub fn new(entries: u64) -> Self {
        let clock = ManualClock::new(NOW);
        let wal = FakeWal::new();
        let store = Arc::new(FakeStore::default());
        // Room for the entries and their interned strings.
        let config = RecentConfig::new(entries * (ENTRY_BYTES + 256), StoreFlavour::SingleNode);
        let (index, writer) =
            RecentIndex::new(config, Arc::new(clock.clone()), Arc::new(wal.clone()));
        let service = QueryService::new(
            Stores::new(Arc::clone(&store) as _),
            Arc::new(clock.clone()),
            Arc::clone(&index),
            EPOCH,
        );
        Self {
            clock,
            wal,
            store,
            index,
            writer,
            service,
            config,
            log: Vec::new(),
            watermark: Lsn::ZERO,
            next: 1,
            stored_columns: BTreeMap::new(),
        }
    }

    /// Gives a span `columns` of its `span_core` row that the recent index does not keep, such as its status
    /// message: the shipper writes them when it lands the span, and until then the span has none. The service
    /// among them is also its trace's head row's, when the span is the head.
    pub fn set_stored_columns(&mut self, entry: &SpanEntry, columns: Vec<(&'static str, Value)>) {
        let key = (entry.summary.trace_id, entry.summary.span_id);
        self.stored_columns.insert(key, columns);
    }

    fn append(&mut self, frame: impl FnOnce(Lsn) -> Frame) -> Lsn {
        let lsn = Lsn::new(self.next);
        self.next += 1;
        self.log.push(Logged {
            frame: frame(lsn),
            at: self.clock.now(),
        });
        self.wal.set_durable(lsn);
        lsn
    }

    /// Stores a trace of one root span as a node wrote it before schema step 0006 gave trace heads a service: the
    /// span's `span_core` row names `service`, and the trace's `trace_heads` row has none. Only the store holds the
    /// trace.
    pub fn store_before_the_service_step(&self, entry: &SpanEntry, service: &str) {
        let lsn = Lsn::new(900);
        let mut core = span_core_row(entry, lsn, NOW);
        set_core_columns(&mut core, &[("service_name", text(service))]);
        self.store.insert(TableId::SpanCore, core);
        let head = trace_head_row(entry, HeadKind::Root, lsn, NOW);
        self.store.insert(TableId::TraceHeads, head);
        for row in trace_stats_rows(std::slice::from_ref(entry), lsn) {
            self.store.insert(TableId::TraceStats, row);
        }
    }

    /// Makes a frame of spans durable (the ack) without stage B applying it.
    pub fn ack_only(&mut self, spans: Vec<SpanEntry>) -> Lsn {
        let received_at = self.clock.wall_now();
        self.append(|lsn| Frame::Spans {
            lsn,
            received_at,
            spans,
        })
    }

    /// Stage B applies every frame it has not applied yet.
    pub fn apply_pending(&mut self) {
        let applied = self.index.applied();
        for logged in &self.log {
            let lsn = frame_lsn(&logged.frame);
            if lsn > applied {
                self.writer.apply(logged.frame.clone());
            }
        }
    }

    /// Acks a frame of spans and lets stage B apply it.
    pub fn ack(&mut self, spans: Vec<SpanEntry>) -> Lsn {
        let lsn = self.ack_only(spans);
        self.apply_pending();
        lsn
    }

    /// The shipper lands every span frame at or below `through` in the store. Landing twice changes nothing.
    pub fn ship(&mut self, through: Lsn) {
        for logged in &self.log {
            let Frame::Spans {
                lsn,
                received_at,
                spans,
            } = &logged.frame
            else {
                continue;
            };
            if *lsn > through {
                continue;
            }
            for entry in spans {
                let mut row = span_core_row(entry, *lsn, *received_at);
                let key = (entry.summary.trace_id, entry.summary.span_id);
                let stored = self.stored_columns.get(&key);
                if let Some(columns) = stored {
                    set_core_columns(&mut row, columns);
                }
                self.store.insert(TableId::SpanCore, row);
                if let Some(kind) = entry.head {
                    let mut row = trace_head_row(entry, kind, *lsn, *received_at);
                    if let Some(columns) = stored {
                        set_head_service(&mut row, columns);
                    }
                    self.store.insert(TableId::TraceHeads, row);
                }
            }
            for row in trace_stats_rows(spans, *lsn) {
                self.store.insert(TableId::TraceStats, row);
            }
            for (table_id, id) in [
                (
                    TableId::SessionRollup,
                    session_of as fn(&SpanSummary) -> &str,
                ),
                (TableId::UserRollup, user_of),
            ] {
                for row in rollup_rows(table_id, spans, *lsn, id) {
                    self.store.insert(table_id, row);
                }
            }
        }
    }

    /// Appends and applies the checkpoint of everything at or below `last_lsn`.
    pub fn checkpoint(&mut self, last_lsn: Lsn) {
        self.watermark = last_lsn;
        self.append(|lsn| Frame::Checkpoint { lsn, last_lsn });
        self.apply_pending();
    }

    /// Ships, checkpoints and lets the visibility grace pass, so the index lets go of what the store serves.
    pub fn settle(&mut self) {
        let through = Lsn::new(self.next - 1);
        self.ship(through);
        self.checkpoint(through);
        self.clock.advance(GRACE);
        self.writer.maintain();
    }

    /// A crash and a recovery: the index is rebuilt from the WAL (contract 4.6 step 7), with every frame above
    /// the watermark plus the frames at or below it that are younger than the visibility grace.
    pub fn restart(&mut self) {
        let now = self.clock.now();
        let watermark = self.watermark;
        let replay: Vec<Frame> = self
            .log
            .iter()
            .filter(|logged| {
                let young = now.saturating_duration_since(logged.at) < GRACE;
                frame_lsn(&logged.frame) > watermark || young
            })
            .map(|logged| logged.frame.clone())
            .collect();
        let (index, writer) = RecentIndex::rebuild(
            self.config,
            Arc::new(self.clock.clone()),
            Arc::new(self.wal.clone()),
            watermark,
            replay,
        );
        self.service = QueryService::new(
            Stores::new(Arc::clone(&self.store) as _),
            Arc::new(self.clock.clone()),
            Arc::clone(&index),
            EPOCH,
        );
        self.index = index;
        self.writer = writer;
    }
}

/// Four traces in the store, 40 to 10 ms before [`NOW`], each span's service written as the shipper writes it:
/// 1. its root span 10 is go-orders-service's;
/// 2. its root span 20 is billing's;
/// 3. its root span 30 is billing's, and its child span 31 is go-orders-service's;
/// 4. stored before schema step 0006: its root span 40 is go-orders-service's, and its head row has no service.
pub fn four_services() -> World {
    let mut world = World::new(100);
    let at = |ms: i64| NOW.saturating_add_micros(ms * 1_000);
    let served = |world: &mut World, entry: SpanEntry, service: &str| {
        world.set_stored_columns(&entry, vec![("service_name", text(service))]);
        entry
    };
    let first = served(&mut world, span(1, 10, 0, at(-40)), "go-orders-service");
    let second = served(&mut world, span(2, 20, 0, at(-30)), "billing");
    let third = served(&mut world, span(3, 30, 0, at(-20)), "billing");
    let child = served(&mut world, span(3, 31, 30, at(-19)), "go-orders-service");
    world.ack(vec![first, second, third, child]);
    world.settle();
    world.store_before_the_service_step(&span(4, 40, 0, at(-10)), "go-orders-service");
    world
}

/// Four spans of trace 1 whose text holds the word `disk`, newest first along the key of search hits: 12 and 11
/// share a minute, where that key orders them by span id while `span_core`'s own key puts 11, the later start,
/// first; then 13 and 14, a minute apart. 11 and 12 hold the word in their status messages ("Disk quota
/// exceeded", "disk full"), 13 and 14 in their inputs. 12 and 13 are bob's in `dev`, 11 and 14 ada's in `prod`.
pub fn disks() -> World {
    let mut world = World::new(100);
    let at = |seconds: i64| NOW.saturating_add_micros(seconds * 1_000_000);
    let of = |mut entry: SpanEntry, environment: &str, user: &str| {
        entry.summary.environment = Arc::from(environment);
        entry.summary.user_id = Arc::from(user);
        entry
    };
    let quota = of(span(1, 11, 0, at(-10)), "prod", "ada");
    let full = of(span(1, 12, 11, at(-20)), "dev", "bob");
    let input = of(span(1, 13, 11, at(-90)), "dev", "bob");
    let drive = of(span(1, 14, 11, at(-150)), "prod", "ada");
    world.set_stored_columns(
        &quota,
        vec![("status_message", text("Disk quota exceeded"))],
    );
    world.set_stored_columns(&full, vec![("status_message", text("disk full"))]);
    let lsn = world.ack(vec![quota, full, input.clone(), drive.clone()]);
    for (entry, words) in [(&input, "disk"), (&drive, "a disk drive")] {
        world.store.insert(
            TableId::SpanPayload,
            span_payload_row(entry, lsn, NOW, words, &[]),
        );
    }
    world.settle();
    world
}

fn frame_lsn(frame: &Frame) -> Lsn {
    match frame {
        Frame::Spans { lsn, .. }
        | Frame::Checkpoint { lsn, .. }
        | Frame::Quarantine { lsn, .. }
        | Frame::Tombstone { lsn, .. }
        | Frame::Other { lsn } => *lsn,
    }
}

/// Runs a future that never waits on the clock.
pub fn run<T>(future: impl Future<Output = T>) -> T {
    futures::executor::block_on(future)
}
