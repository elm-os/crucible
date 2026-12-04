//! The trace list, its live tail and data bounds.

use std::sync::Arc;
use std::time::Duration;

use crucible_plan::{Filter, Node, QueryPlan, TextField, Value};
use crucible_query::{
    Consistency, HeadCursor, Hidden, HiddenSelector, HiddenSource, MinuteRange, PageCursor,
    PartialReason, QueryServiceError, TraceListItem, TraceListPage, TraceListQuery, TraceTail,
    TraceTailQuery,
};
use crucible_recent::SpanEntry;
use crucible_records::{
    FactTargetKind, HeadKind, Lsn, ProjectId, SpanId, TableId, TagOp, TimeWindow, Timestamp,
    TraceId, Uuid, WalEpoch,
};

use crate::store::stored_row;
use crate::world::{
    DAY, EPOCH, NOW, World, ctx, project, run, span, span_id, span_payload_row, tagged_head_row,
    trace,
};

const MS: i64 = 1_000;

/// The day that holds [`NOW`], plus a day either side.
pub fn window() -> TimeWindow {
    TimeWindow::new(
        NOW.saturating_add_micros(-DAY),
        NOW.saturating_add_micros(DAY),
    )
    .unwrap()
}

fn at(ms: i64) -> Timestamp {
    NOW.saturating_add_micros(ms * MS)
}

fn page(world: &World, limit: u32, cursor: Option<PageCursor>) -> TraceListPage {
    let query = TraceListQuery {
        window: window(),
        filter: Filter::all(),
        limit: Some(limit),
        cursor,
    };
    run(world.service.trace_list(&ctx(1), query)).unwrap()
}

fn tail(world: &World, since: HeadCursor) -> TraceTail {
    let query = TraceTailQuery {
        window: window(),
        filter: Filter::all(),
        limit: Some(10),
        since,
    };
    run(world.service.trace_list_since(&ctx(1), query)).unwrap()
}

fn traces(items: &[TraceListItem]) -> Vec<TraceId> {
    items.iter().map(|item| item.head.trace_id).collect()
}

/// A span that is not a root and that stage B made the provisional head of its trace.
fn provisional(trace_n: u64, id: u64, start: Timestamp) -> SpanEntry {
    SpanEntry {
        head: Some(HeadKind::Provisional),
        ..span(trace_n, id, 999, start)
    }
}

fn named(mut entry: SpanEntry, trace_name: &str, user: &str) -> SpanEntry {
    entry.summary.trace_name = Arc::from(trace_name);
    entry.summary.user_id = Arc::from(user);
    entry
}

/// A trace-level tag edit of trace `trace_n` in the store: `op` of `tag` at `version`.
fn tag_edit(trace_n: u64, tag: &str, op: TagOp, version: u64, retracted: bool) -> Vec<Value> {
    stored_row(
        TableId::FactTags,
        &[
            ("project_id", Value::Uuid(project(1).uuid())),
            ("key", Value::String(tag.to_owned())),
            ("target_day", Value::Date(NOW.date())),
            ("target_time", Value::Time(NOW)),
            ("trace_id", Value::Bytes(trace(trace_n).to_bytes().to_vec())),
            ("version", Value::UInt(version)),
            (
                "fact_id",
                Value::Uuid(Uuid::from_v7_parts(1_794_907_800_000, u128::from(version))),
            ),
            ("target_kind", Value::Enum(FactTargetKind::Trace.value())),
            ("retracted", Value::UInt(u64::from(retracted))),
            ("op", Value::Enum(op.value())),
        ],
    )
}

/// The trace list's `tags` filter tests each trace's effective tags, its ingest tags with its latest tag edits
/// applied (contract 3.8), as its rows show them. Trace 1, sent with `beta`, then tagged `reviewed` and untagged
/// `beta`, is found by `reviewed` and not by `beta`. Trace 2 lost `beta` and got it back. Trace 3's latest edit of
/// `reviewed` is a retraction, which counts as no edit.
#[test]
fn the_tags_filter_matches_the_effective_tags() {
    let world = World::new(100);
    for (n, tags) in [(1, &["beta"][..]), (2, &["beta"][..]), (3, &[][..])] {
        let root = span(n, 10 * n, 0, at(-(n as i64)));
        let head = tagged_head_row(&root, tags, Lsn::new(n), NOW);
        world.store.insert(TableId::TraceHeads, head);
    }
    for edit in [
        tag_edit(1, "reviewed", TagOp::Add, 1, false),
        tag_edit(1, "beta", TagOp::Remove, 2, false),
        tag_edit(2, "beta", TagOp::Remove, 3, false),
        tag_edit(2, "beta", TagOp::Add, 4, false),
        tag_edit(3, "reviewed", TagOp::Add, 5, false),
        tag_edit(3, "reviewed", TagOp::Add, 6, true),
    ] {
        world.store.insert(TableId::FactTags, edit);
    }
    let filtered = |tags: &[&str]| {
        let query = TraceListQuery {
            window: window(),
            filter: Filter::Tags(tags.iter().map(|tag| (*tag).to_owned()).collect()),
            limit: Some(10),
            cursor: None,
        };
        run(world.service.trace_list(&ctx(1), query)).unwrap()
    };
    let reviewed = filtered(&["reviewed"]);
    assert_eq!(traces(&reviewed.data), [trace(1)]);
    assert_eq!(reviewed.data[0].facts.tags, [Arc::from("reviewed")]);
    assert_eq!(traces(&filtered(&["beta"]).data), [trace(2)]);
    assert_eq!(
        traces(&filtered(&["reviewed", "beta"]).data),
        [trace(1), trace(2)]
    );
    let not_reviewed = TraceListQuery {
        window: window(),
        filter: Filter::Not(Box::new(Filter::Tags(vec!["reviewed".to_owned()]))),
        limit: Some(10),
        cursor: None,
    };
    let page = run(world.service.trace_list(&ctx(1), not_reviewed)).unwrap();
    assert_eq!(traces(&page.data), [trace(2), trace(3)]);
}

/// `has_errors` on the trace list tests the trace, not its head: it keeps trace 1, whose only failed span is a
/// child, and trace 3, whose root logged an error, and drops trace 2, which has no error; it holds beside a
/// metadata condition, and `false` keeps exactly the traces without an error.
#[test]
fn has_errors_keeps_the_traces_with_a_failed_span() {
    let mut world = World::new(100);
    let mut failed = span(1, 11, 10, at(-29));
    failed.summary.status_code = crucible_records::StatusCode::Error;
    let mut logged = span(3, 30, 0, at(-10));
    logged.summary.level = crucible_records::Level::Error;
    let lsn = world.ack(vec![span(1, 10, 0, at(-30)), failed.clone()]);
    world.ack(vec![span(2, 20, 0, at(-20)), span(2, 21, 20, at(-19))]);
    world.ack(vec![logged.clone()]);
    for entry in [&failed, &logged] {
        let team = if entry.summary.span_id == span_id(11) {
            "team=pay"
        } else {
            "team=ops"
        };
        world.store.insert(
            TableId::SpanPayload,
            span_payload_row(entry, lsn, NOW, "", &[team]),
        );
    }
    world.settle();
    let filtered = |filter: Filter| {
        let query = TraceListQuery {
            window: window(),
            filter,
            limit: Some(10),
            cursor: None,
        };
        traces(&run(world.service.trace_list(&ctx(1), query)).unwrap().data)
    };
    assert_eq!(filtered(Filter::HasErrors(true)), [trace(3), trace(1)]);
    assert_eq!(filtered(Filter::HasErrors(false)), [trace(2)]);
    let pay = Filter::Metadata {
        key: "team".to_owned(),
        value: "pay".to_owned(),
    };
    assert_eq!(
        filtered(Filter::And(vec![Filter::HasErrors(true), pay])),
        [trace(1)]
    );
}

/// The sums rule of contract 3.1 on the list: a usage aggregate is counted as a span and left out of the token
/// and cost sums, whether the trace is read from the index or from the store.
#[test]
fn token_and_cost_sums_leave_out_a_usage_aggregate_from_either_source() {
    let mut world = World::new(100);
    let mut root = span(1, 10, 0, at(-30));
    root.summary.usage_aggregate = true;
    let lsn = world.ack(vec![root, span(1, 11, 10, at(-29))]);
    let sums = |world: &World| {
        let summary = page(world, 10, None).data[0].summary.clone();
        (
            summary.span_count,
            summary.total_cost_nusd.nanos(),
            summary.input_tokens,
            summary.output_tokens,
            summary.total_tokens,
        )
    };
    // Each span reports a cost of 7 and 1, 2 and 3 tokens: the child alone is summed.
    assert_eq!(sums(&world), (2, 7, 1, 2, 3));
    world.ship(lsn);
    world.checkpoint(lsn);
    assert_eq!(sums(&world), (2, 7, 1, 2, 3));
}

#[test]
fn the_first_page_merges_the_store_and_the_index_newest_first() {
    let mut world = World::new(100);
    // Trace 1 is in the store only, trace 2 in both, trace 3 in the index only.
    world.ack(vec![
        named(span(1, 10, 0, at(-30)), "checkout", "ada"),
        span(1, 11, 10, at(-29)),
    ]);
    world.settle();
    let lsn = world.ack(vec![span(2, 20, 0, at(-20))]);
    world.ship(lsn);
    world.checkpoint(lsn);
    world.ack(vec![
        named(span(3, 30, 0, at(-10)), "search", "bob"),
        span(3, 31, 30, at(-9)),
    ]);

    let first = page(&world, 10, None);
    assert_eq!(traces(&first.data), [trace(3), trace(2), trace(1)]);
    let recent: Vec<bool> = first.data.iter().map(|item| item.recent).collect();
    assert_eq!(recent, [true, false, false]);
    assert!(!first.has_more && first.next_cursor.is_none());
    assert!(!first.meta.partial && first.meta.consistency == Consistency::Strong);
    assert_eq!(first.meta.as_of, world_now(&world));

    // The merged aggregates and the resolved picks, from either source.
    let (newest, oldest) = (&first.data[0].summary, &first.data[2].summary);
    assert_eq!(
        (newest.span_count, &*newest.trace_name, &*newest.user_id),
        (2, "search", "bob")
    );
    assert_eq!(
        (oldest.span_count, &*oldest.trace_name, &*oldest.user_id),
        (2, "checkout", "ada")
    );
    assert_eq!((oldest.min_start, oldest.max_end), (at(-30), at(-28)));
    assert_eq!(
        (
            oldest.total_cost_nusd.nanos(),
            oldest.total_tokens,
            oldest.has_root
        ),
        (14, 6, true)
    );
    // Trace 2 is in both places, and its checkpoint has confirmed it: counted once.
    assert_eq!(first.data[1].summary.span_count, 1);
    // A head names the same environment whether it is read from the store or from the index: the default of
    // a span that names none, and the span's own value otherwise.
    assert_eq!(&*first.data[2].head.environment, "default");
    assert_eq!(&*first.data[0].head.environment, "default");
    let mut staged = span(4, 40, 0, at(-5));
    staged.summary.environment = "staging".into();
    let lsn = world.ack(vec![staged]);
    let from_index = page(&world, 10, None).data[0].head.clone();
    assert_eq!(
        (from_index.trace_id, &*from_index.environment),
        (trace(4), "staging")
    );
    world.ship(lsn);
    world.checkpoint(lsn);
    world.settle();
    let from_store = page(&world, 10, None).data[0].head.clone();
    assert_eq!(
        (from_store.trace_id, &*from_store.environment),
        (trace(4), "staging")
    );
    assert_eq!(first.data[0].head.head_kind, HeadKind::Root);
}

fn world_now(world: &World) -> Timestamp {
    crucible_env::Clock::wall_now(&world.clock)
}

#[test]
fn a_provisional_head_is_shown_only_while_its_trace_has_no_root() {
    let mut world = World::new(100);
    // Trace 1: a child arrives first and becomes the provisional head. Trace 2: only ever a child.
    world.ack(vec![
        provisional(1, 11, at(-50)),
        provisional(2, 21, at(-40)),
    ]);
    world.settle();
    let both = page(&world, 10, None);
    assert_eq!(traces(&both.data), [trace(2), trace(1)]);
    assert!(
        both.data
            .iter()
            .all(|item| item.head.head_kind == HeadKind::Provisional)
    );
    assert!(!both.data[0].summary.has_root);

    // The root of trace 1 arrives, later than its child started. The provisional head is hidden, in the index
    // as in the store, and the trace is listed once, at its root.
    world.ack(vec![span(1, 10, 0, at(-45))]);
    let listed = page(&world, 10, None);
    assert_eq!(traces(&listed.data), [trace(2), trace(1)]);
    assert_eq!(listed.data[1].head.head_kind, HeadKind::Root);
    assert_eq!(listed.data[1].head.start_time, at(-45));
    assert!(listed.data[1].recent && listed.data[1].summary.has_root);
    assert_eq!(listed.data[1].summary.span_count, 2);
    world.settle();
    let listed = page(&world, 10, None);
    assert_eq!(traces(&listed.data), [trace(2), trace(1)]);
    assert!(listed.data.iter().all(|item| !item.recent));
}

/// Trace T: three spans without a parent, a, b and c.
const T: u64 = 7;
/// Trace U: one root.
const U: u64 = 8;

/// The parentless spans a, b and c of trace T, starting at t1 < t2 < t3, and the root of trace U, which starts
/// between t2 and t3.
fn parentless() -> [SpanEntry; 4] {
    [
        span(T, 71, 0, at(-40)),
        span(T, 72, 0, at(-30)),
        span(T, 73, 0, at(-10)),
        span(U, 81, 0, at(-20)),
    ]
}

/// The head of each listed trace: its trace, span and start.
fn heads(items: &[TraceListItem]) -> Vec<(TraceId, SpanId, Timestamp)> {
    items
        .iter()
        .map(|item| (item.head.trace_id, item.head.span_id, item.head.start_time))
        .collect()
}

/// U, then T headed by a: what the list shows of [`parentless`].
fn u_then_t_headed_by(id: u64, start: Timestamp) -> Vec<(TraceId, SpanId, Timestamp)> {
    vec![
        (trace(U), span_id(81), at(-20)),
        (trace(T), span_id(id), start),
    ]
}

/// Pages through the list `limit` traces at a time, at most `pages` pages, from `cursor`.
fn paged(
    world: &World,
    limit: u32,
    pages: usize,
    mut cursor: Option<PageCursor>,
) -> Vec<(TraceId, SpanId, Timestamp)> {
    let mut seen = Vec::new();
    for _ in 0..pages {
        let one = page(world, limit, cursor);
        seen.extend(heads(&one.data));
        cursor = one.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    seen
}

/// A trace whose spans include several without a parent is one row, headed by the earliest of them as the trace
/// page heads it: from the store, paged one trace at a time with no trace twice.
#[test]
fn a_trace_with_several_parentless_spans_is_one_row_headed_by_the_earliest() {
    let mut world = World::new(100);
    world.ack(parentless().to_vec());
    world.settle();
    let listed = page(&world, 50, None);
    assert_eq!(heads(&listed.data), u_then_t_headed_by(71, at(-40)));
    assert!(listed.data.iter().all(|item| !item.recent));
    assert_eq!(paged(&world, 1, 3, None), u_then_t_headed_by(71, at(-40)));
}

#[test]
fn several_parentless_spans_only_the_recent_index_holds_are_one_row() {
    let mut world = World::new(100);
    world.ack(parentless().to_vec());
    let listed = page(&world, 50, None);
    assert_eq!(heads(&listed.data), u_then_t_headed_by(71, at(-40)));
    assert!(listed.data.iter().all(|item| item.recent));
    assert_eq!(paged(&world, 1, 3, None), u_then_t_headed_by(71, at(-40)));
}

/// The unfiltered list merges the recent index: an earlier parentless span that only the index holds heads the
/// trace over the later ones the store serves.
#[test]
fn an_earlier_parentless_span_in_the_index_heads_the_trace_over_the_stored_ones() {
    let mut world = World::new(100);
    let [a, b, c, u] = parentless();
    world.ack(vec![b, c, u]);
    world.settle();
    world.ack(vec![a]);
    let listed = page(&world, 50, None);
    assert_eq!(heads(&listed.data), u_then_t_headed_by(71, at(-40)));
    assert!(listed.data[1].recent);
    assert_eq!(paged(&world, 1, 3, None), u_then_t_headed_by(71, at(-40)));
}

/// Later pages keep the `as_of` of the first: a parentless span a0 of T that starts before a and arrives after
/// the first page does not change the head the run shows, and no page of the run shows T twice.
#[test]
fn a_parentless_span_that_arrived_after_as_of_does_not_change_the_head() {
    let mut world = World::new(100);
    world.ack(parentless().to_vec());
    world.settle();
    let first = page(&world, 1, None);
    assert_eq!(heads(&first.data), [(trace(U), span_id(81), at(-20))]);
    world.clock.advance(Duration::from_millis(5));
    world.ack(vec![span(T, 70, 0, at(-50))]);
    let second = page(&world, 1, first.next_cursor);
    assert_eq!(heads(&second.data), [(trace(T), span_id(71), at(-40))]);
    assert!(!second.has_more && second.next_cursor.is_none());
    // The same once the store serves a0 and the index let go of it.
    world.settle();
    let again = page(&world, 1, first.next_cursor);
    assert_eq!(heads(&again.data), [(trace(T), span_id(71), at(-40))]);
    // A new first page sees a0.
    assert_eq!(
        heads(&page(&world, 50, None).data),
        u_then_t_headed_by(70, at(-50))
    );
}

/// The pending deletions of one user, received a second after [`NOW`].
#[derive(Debug)]
struct Deleting(&'static str);

impl HiddenSource for Deleting {
    fn hidden(&self, project_id: ProjectId) -> Vec<Hidden> {
        let request = Hidden {
            selector: HiddenSelector::User(self.0.to_owned()),
            requested_at: NOW.saturating_add_micros(1_000_000),
        };
        if project_id == project(1) {
            vec![request]
        } else {
            Vec::new()
        }
    }
}

/// A parentless span that a pending deletion hides does not head its trace: the next one does, whether the
/// index or the store holds them.
#[test]
fn a_hidden_parentless_span_does_not_head_its_trace() {
    let mut world = World::new(100);
    world.service = world.service.clone().with_hidden(Arc::new(Deleting("ada")));
    let [a, b, c, u] = parentless();
    world.ack(vec![named(a, "", "ada"), b, c, u]);
    assert_eq!(
        heads(&page(&world, 50, None).data),
        u_then_t_headed_by(72, at(-30))
    );
    world.settle();
    assert_eq!(
        heads(&page(&world, 50, None).data),
        u_then_t_headed_by(72, at(-30))
    );
}

/// The head of a trace is its earliest parentless span, and conditions on head fields test the head: a filter
/// that only b matches leaves T out, one that a matches lists T headed by a.
#[test]
fn head_conditions_test_the_earliest_parentless_span() {
    let mut world = World::new(100);
    let [a, mut b, c, u] = parentless();
    b.summary.environment = "staging".into();
    world.ack(vec![a, b, c, u]);
    world.settle();
    let filtered = |environment: &str| {
        let query = TraceListQuery {
            window: window(),
            filter: Filter::Text(TextField::Environment, vec![environment.to_owned()]),
            limit: Some(50),
            cursor: None,
        };
        run(world.service.trace_list(&ctx(1), query)).unwrap()
    };
    assert_eq!(heads(&filtered("staging").data), []);
    assert_eq!(
        heads(&filtered("default").data),
        u_then_t_headed_by(71, at(-40))
    );
}

/// A later parentless span of a trace the list already shows is not a new trace to live tail.
#[test]
fn live_tail_does_not_count_a_later_parentless_span_as_a_new_trace() {
    let mut world = World::new(100);
    world.ack(parentless().to_vec());
    world.settle();
    let first = page(&world, 10, None);
    assert_eq!(heads(&first.data), u_then_t_headed_by(71, at(-40)));
    let cursor = first.head_cursor.unwrap();
    world.clock.advance(Duration::from_millis(5));
    world.ack(vec![span(T, 74, 0, at(-5))]);
    let fresh = tail(&world, cursor);
    assert!(fresh.data.is_empty() && fresh.new_count == 0 && !fresh.has_more);
    world.settle();
    let settled = tail(&world, cursor);
    assert!(settled.data.is_empty() && settled.new_count == 0);
}

/// The reads of the earliest root heads of a page: one aggregate over `trace_heads` per read.
fn root_reads(world: &World) -> usize {
    let of_heads = |plan: &QueryPlan| matches!(plan.root(), Node::Aggregate(a) if a.table() == TableId::TraceHeads);
    world
        .store
        .executed()
        .iter()
        .filter(|plan| of_heads(plan))
        .count()
}

/// A root that starts with its trace's earliest head is the trace's earliest root, so a page of such traces reads
/// no earliest roots; a trace whose spans include several without a parent costs one read.
#[test]
fn the_earliest_roots_are_read_only_for_a_trace_with_an_earlier_head() {
    let mut world = World::new(100);
    world.ack(vec![span(U, 81, 0, at(-20)), provisional(9, 91, at(-25))]);
    world.settle();
    assert_eq!(traces(&page(&world, 50, None).data), [trace(U), trace(9)]);
    assert_eq!(root_reads(&world), 0);
    let [a, b, c, _] = parentless();
    world.ack(vec![a, b, c]);
    world.settle();
    let listed = page(&world, 50, None);
    assert_eq!(traces(&listed.data), [trace(U), trace(9), trace(T)]);
    assert_eq!(listed.data[2].head.span_id, span_id(71));
    assert_eq!(root_reads(&world), 1);
}

#[test]
fn live_tail_returns_what_arrived_after_the_head_cursor() {
    let mut world = World::new(100);
    world.ack(vec![span(1, 10, 0, at(-30))]);
    world.settle();
    let first = page(&world, 10, None);
    let cursor = first.head_cursor.unwrap();

    // Nothing new yet.
    let quiet = tail(&world, cursor);
    assert!(quiet.data.is_empty() && quiet.new_count == 0 && !quiet.has_more);

    // Two traces arrive; one backdated before trace 1, one after it. They arrive in the very microsecond of the
    // cursor's `as_of`, and their LSNs tell that they are new, from the index and later from the store.
    world.ack(vec![span(2, 20, 0, at(-60))]);
    world.ack(vec![span(3, 30, 0, at(-5)), span(1, 11, 10, at(-4))]);
    let fresh = tail(&world, cursor);
    assert_eq!(traces(&fresh.data), [trace(3), trace(2)]);
    assert_eq!((fresh.new_count, fresh.has_more), (2, false));
    assert!(fresh.data.iter().all(|item| item.recent));

    // The same cursor gives the same answer once the store serves the traces and the index forgot them.
    world.settle();
    let settled = tail(&world, cursor);
    assert_eq!(traces(&settled.data), [trace(3), trace(2)]);
    assert!(settled.data.iter().all(|item| !item.recent));
    // The cursor of a tail response moves on, and page cursors are unaffected.
    assert!(tail(&world, fresh.head_cursor).data.is_empty());
    assert_ne!(fresh.head_cursor, cursor);
    assert_eq!(
        traces(&page(&world, 10, None).data),
        [trace(3), trace(1), trace(2)]
    );
}

#[test]
fn live_tail_finds_a_head_that_was_durable_but_unapplied_when_the_cursor_was_issued() {
    let mut world = World::new(100);
    world.ack(vec![span(1, 10, 0, at(-30))]);
    world.settle();
    // Trace 2 is acknowledged before the first page, and stage B applies it only after that page is served, so
    // it arrived before the cursor's `as_of` and the page did not show it.
    world.ack_only(vec![span(2, 20, 0, at(-20))]);
    world.clock.advance(Duration::from_millis(5));
    let first = page(&world, 10, None);
    assert_eq!(traces(&first.data), [trace(1)]);
    let cursor = first.head_cursor.unwrap();
    world.apply_pending();
    // The store serves it and the index forgets it before the next poll: its LSN alone says it is new.
    world.settle();
    let fresh = tail(&world, cursor);
    assert_eq!(traces(&fresh.data), [trace(2)]);
    assert!(!fresh.data[0].recent);
}

#[test]
fn live_tail_finds_a_head_that_arrived_after_the_cursors_as_of_below_its_lsn() {
    // A head that arrived after the cursor's `as_of` but whose LSN is not above the cursor's: its page left it
    // out by arrival. The service reads the applied LSN before the clock, so on one clock this takes a wall clock
    // that stepped back; the cursor is built by hand.
    let mut world = World::new(100);
    world.clock.advance(Duration::from_millis(5));
    let lsn = world.ack(vec![span(1, 10, 0, at(-30))]);
    let cursor = HeadCursor::from_parts(project(1), window(), NOW, EPOCH, lsn);
    world.settle();
    assert_eq!(traces(&tail(&world, cursor).data), [trace(1)]);
}

#[test]
fn live_tail_does_not_repeat_a_head_that_arrived_in_the_cursors_microsecond() {
    let mut world = World::new(100);
    // Trace 1 arrives at the instant the first page is served, which shows it.
    world.ack(vec![span(1, 10, 0, at(-30))]);
    let first = page(&world, 10, None);
    assert_eq!(traces(&first.data), [trace(1)]);
    assert_eq!(first.meta.as_of, NOW);
    let cursor = first.head_cursor.unwrap();
    assert!(tail(&world, cursor).data.is_empty());
    world.settle();
    assert!(tail(&world, cursor).data.is_empty());
}

#[test]
fn a_head_cursor_of_another_wal_is_read_by_arrival() {
    let mut world = World::new(100);
    world.ack(vec![span(1, 10, 0, at(-30))]);
    world.clock.advance(Duration::from_millis(5));
    let first = page(&world, 10, None);
    let (project_id, window, as_of, _, _) = first.head_cursor.unwrap().parts();
    // The position of another node, whose LSNs run far ahead of this node's.
    let foreign = HeadCursor::from_parts(
        project_id,
        window,
        as_of,
        WalEpoch::from_bytes([7; 16]),
        Lsn::new(1_000),
    );
    world.clock.advance(Duration::from_millis(5));
    world.ack(vec![span(2, 20, 0, at(-20))]);
    // By LSN nothing here is above 1,000; by arrival trace 2 is new and trace 1 is not.
    assert_eq!(traces(&tail(&world, foreign).data), [trace(2)]);
    world.settle();
    assert_eq!(traces(&tail(&world, foreign).data), [trace(2)]);
}

#[test]
fn new_count_saturates_and_has_more_reports_the_overflow() {
    let mut world = World::new(1_000);
    let cursor = page(&world, 10, None).head_cursor.unwrap();
    world.clock.advance(Duration::from_millis(5));
    for n in 1..=120 {
        world.ack(vec![span(n, n, 0, at(n as i64))]);
    }
    let fresh = tail(&world, cursor);
    assert_eq!(
        (fresh.data.len(), fresh.new_count, fresh.has_more),
        (10, 100, true)
    );
    assert_eq!(fresh.data[0].head.trace_id, trace(120));
    world.settle();
    let settled = tail(&world, cursor);
    assert_eq!(
        (settled.data.len(), settled.new_count, settled.has_more),
        (10, 100, true)
    );
    assert_eq!(traces(&settled.data), traces(&fresh.data));
}

#[test]
fn a_filtered_list_reads_the_store_only_and_says_when_that_trails() {
    let mut world = World::new(100);
    world.ack(vec![named(span(1, 10, 0, at(-30)), "", "ada")]);
    world.ack(vec![named(span(2, 20, 0, at(-20)), "", "bob")]);
    world.settle();
    world.ack(vec![named(span(3, 30, 0, at(-10)), "", "ada")]);
    let filtered = |world: &World| {
        let query = TraceListQuery {
            window: window(),
            filter: Filter::Text(TextField::UserId, vec!["ada".to_owned()]),
            limit: None,
            cursor: None,
        };
        run(world.service.trace_list(&ctx(1), query)).unwrap()
    };
    // The index keeps no column to filter on, so its head is left out and the response is marked.
    let listed = filtered(&world);
    assert_eq!(traces(&listed.data), [trace(1)]);
    assert_eq!(listed.meta.consistency, Consistency::Lagging);
    world.settle();
    let listed = filtered(&world);
    assert_eq!(traces(&listed.data), [trace(3), trace(1)]);
    assert_eq!(listed.meta.consistency, Consistency::Strong);
}

#[test]
fn cursors_are_bound_to_their_project_and_window() {
    let mut world = World::new(100);
    for n in 1..=3 {
        world.ack(vec![span(n, n, 0, at(n as i64))]);
    }
    let first = page(&world, 2, None);
    let (next, head) = (first.next_cursor.unwrap(), first.head_cursor.unwrap());
    assert!(first.has_more);
    let (_, _, as_of, last) = next.parts();
    assert_eq!(last, first.data[1].head.key());
    assert_eq!(
        head.parts(),
        (project(1), window(), as_of, EPOCH, world.index.applied())
    );

    let other_window = TimeWindow::new(window().from(), NOW).unwrap();
    let list = |cursor, window| {
        let query = TraceListQuery {
            window,
            filter: Filter::all(),
            limit: Some(2),
            cursor: Some(cursor),
        };
        run(world.service.trace_list(&ctx(1), query))
    };
    let foreign = PageCursor::from_parts(project(2), window(), as_of, last);
    assert_eq!(
        list(foreign, window()).unwrap_err().problem_code(),
        "cursor_invalid"
    );
    assert_eq!(
        list(next, other_window),
        Err(QueryServiceError::CursorInvalid)
    );
    assert_eq!(traces(&list(next, window()).unwrap().data), [trace(1)]);

    let since = |since, window| {
        let query = TraceTailQuery {
            window,
            filter: Filter::all(),
            limit: None,
            since,
        };
        run(world.service.trace_list_since(&ctx(1), query))
    };
    let foreign = HeadCursor::from_parts(project(2), window(), as_of, EPOCH, Lsn::ZERO);
    assert_eq!(
        since(foreign, window()),
        Err(QueryServiceError::CursorInvalid)
    );
    assert_eq!(
        since(head, other_window),
        Err(QueryServiceError::CursorInvalid)
    );
    assert!(since(head, window()).is_ok());

    for limit in [0, 201] {
        let query = TraceListQuery {
            window: window(),
            filter: Filter::all(),
            limit: Some(limit),
            cursor: None,
        };
        let refused = run(world.service.trace_list(&ctx(1), query));
        assert_eq!(refused, Err(QueryServiceError::Validation("limit")));
    }
}

#[test]
fn with_the_store_down_the_list_answers_from_the_index_or_fails() {
    let mut world = World::new(2);
    world.store.set_unavailable(true);
    let query = || TraceListQuery {
        window: window(),
        filter: Filter::all(),
        limit: None,
        cursor: None,
    };
    // Nothing in the index: the read cannot be answered.
    let failed = run(world.service.trace_list(&ctx(1), query())).unwrap_err();
    assert_eq!(failed.problem_code(), "telemetry_store_unavailable");
    let failed = run(world.service.data_bounds(&ctx(1))).unwrap_err();
    assert_eq!(failed.problem_code(), "telemetry_store_unavailable");

    for n in 1..=5 {
        world.ack(vec![span(n, n, 0, at(n as i64))]);
    }
    let listed = run(world.service.trace_list(&ctx(1), query())).unwrap();
    assert!(!listed.data.is_empty() && listed.data.len() < 5);
    assert_eq!(listed.data[0].head.trace_id, trace(5));
    assert_eq!(
        listed.meta.partial_reason,
        Some(PartialReason::StoreUnavailable)
    );
    assert!(!listed.has_more);

    // The store is back; the dropped traces are in neither place until the shipper catches up, and the open
    // gap keeps the list partial until then.
    world.store.set_unavailable(false);
    let listed = run(world.service.trace_list(&ctx(1), query())).unwrap();
    assert!(listed.data.len() < 5 && listed.meta.partial);
    world.settle();
    let listed = run(world.service.trace_list(&ctx(1), query())).unwrap();
    assert_eq!(listed.data.len(), 5);
    assert!(!listed.meta.partial);
}

#[test]
fn data_bounds_merge_the_rollups_with_the_index() {
    let mut world = World::new(100);
    let minute = |m: i64| NOW.floor_minute().saturating_add_micros(m * 60_000_000);
    let empty = run(world.service.data_bounds(&ctx(1))).unwrap();
    assert_eq!(
        (empty.spans, empty.mcp_client, empty.mcp_server),
        (None, None, None)
    );
    assert_eq!(empty.retention_horizon, None);

    let project_id = Value::Uuid(project(1).uuid());
    for m in [-90, -45] {
        let row = [
            ("project_id", project_id.clone()),
            ("minute", Value::Time(minute(m))),
        ];
        world
            .store
            .insert(TableId::SpanMetrics, stored_row(TableId::SpanMetrics, &row));
    }
    for (side, m) in [(1u8, -30), (1, -20), (2, -10)] {
        let row = [
            ("project_id", project_id.clone()),
            ("side", Value::Enum(side)),
            ("minute", Value::Time(minute(m))),
        ];
        world.store.insert(
            TableId::McpToolRollup,
            stored_row(TableId::McpToolRollup, &row),
        );
    }
    let range = |first, last| {
        Some(MinuteRange {
            first: minute(first),
            last: minute(last),
        })
    };
    let stored = run(world.service.data_bounds(&ctx(1))).unwrap();
    assert_eq!(stored.spans, range(-90, -45));
    assert_eq!(
        (stored.mcp_client, stored.mcp_server),
        (range(-30, -20), range(-10, -10))
    );

    // A span the rollup does not hold yet widens the bounds, at minute precision.
    world.ack(vec![span(1, 10, 0, NOW.saturating_add_micros(1))]);
    let merged = run(world.service.data_bounds(&ctx(1))).unwrap();
    assert_eq!(merged.spans, range(-90, 0));
    assert!(!merged.meta.partial);
    assert_eq!(run(world.service.data_bounds(&ctx(2))).unwrap().spans, None);
}
