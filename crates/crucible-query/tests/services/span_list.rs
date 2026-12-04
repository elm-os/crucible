//! The span list and the trace list under a list filter: the merge with the recent index, the store-only read
//! of filtered lists, the semi-joins into the spans of a trace, paging, and `meta` under an outage.

use std::sync::Arc;
use std::time::Duration;

use crucible_plan::{Caller, Filter, TextField, Value};
use crucible_query::{
    Consistency, PartialReason, QueryServiceError, ReadContext, RetentionSettings, SpanListCursor,
    SpanListPage, SpanListQuery, SpanOrder, TraceListQuery,
};
use crucible_recent::{Frame, QuarantineReach, QuarantinedPair, SpanEntry};
use crucible_records::{
    CostSource, Level, Lsn, ObservationType, PartitionId, SpanId, TableId, TimeWindow, Timestamp,
    TraceId,
};

use crate::store::stored_row;
use crate::world::{
    DAY, NOW, World, ctx, failed_generation, project, run, scoped, span, span_id, trace,
};

const MS: i64 = 1_000;

fn at(ms: i64) -> Timestamp {
    NOW.saturating_add_micros(ms * MS)
}

fn window() -> TimeWindow {
    TimeWindow::new(
        NOW.saturating_add_micros(-DAY),
        NOW.saturating_add_micros(DAY),
    )
    .unwrap()
}

fn spans(
    world: &World,
    filter: Filter,
    limit: u32,
    cursor: Option<SpanListCursor>,
) -> SpanListPage {
    let query = SpanListQuery {
        window: window(),
        filter,
        limit: Some(limit),
        cursor,
        order: SpanOrder::StartDesc,
        min_duration_us: None,
    };
    run(world.service.span_list(&ctx(1), query)).unwrap()
}

fn ids(page: &SpanListPage) -> Vec<SpanId> {
    page.data.iter().map(|span| span.summary.span_id).collect()
}

fn typed(mut entry: SpanEntry, kind: ObservationType) -> SpanEntry {
    entry.summary.observation_type = kind;
    entry
}

/// The `span_payload` row of a span with one metadata entry.
fn payload(entry: &SpanEntry, metadata: &str) -> Vec<Value> {
    let s = &entry.summary;
    stored_row(
        TableId::SpanPayload,
        &[
            ("project_id", Value::Uuid(project(1).uuid())),
            ("start_minute", Value::Time(s.start_time.floor_minute())),
            (
                "trace_hash",
                Value::UInt(u64::from(s.trace_id.trace_hash())),
            ),
            ("span_id", Value::Bytes(s.span_id.as_bytes().to_vec())),
            ("trace_id", Value::Bytes(s.trace_id.as_bytes().to_vec())),
            ("start_time", Value::Time(s.start_time)),
            (
                "metadata_kv",
                Value::Array(vec![Value::String(metadata.to_owned())]),
            ),
        ],
    )
}

#[test]
fn the_span_list_merges_the_store_and_the_index_newest_first() {
    let mut world = World::new(100);
    world.ack(vec![span(1, 10, 0, at(-30)), span(1, 11, 10, at(-29))]);
    world.settle();
    world.ack(vec![span(2, 20, 0, at(-20)), span(2, 21, 20, at(-19))]);

    let first = spans(&world, Filter::all(), 3, None);
    assert_eq!(ids(&first), [span_id(21), span_id(20), span_id(11)]);
    assert!(first.has_more);
    assert_eq!(first.meta.consistency, Consistency::Strong);
    assert!(!first.meta.partial);
    // A span acknowledged after the first page, older than its last row, is not on later pages: `as_of`
    // holds them still.
    world.clock.advance(Duration::from_millis(1));
    world.ack(vec![span(3, 30, 0, at(-35))]);
    let second = spans(&world, Filter::all(), 3, first.next_cursor);
    assert_eq!(ids(&second), [span_id(10)]);
    assert!(!second.has_more && second.next_cursor.is_none());
    // A first page sees it.
    let again = spans(&world, Filter::all(), 10, None);
    assert_eq!(again.data.len(), 5);
    assert_eq!(again.data[4].summary.span_id, span_id(30));
}

/// A page keeps each stored span's `span_core` row, so it reads the columns the index does not keep; a span
/// that only the index holds has none of them.
#[test]
fn a_page_reads_the_columns_the_index_does_not_keep_from_the_stored_row() {
    let mut world = World::new(100);
    let failed = failed_generation(&mut world, 1, 10, 0, at(-30));
    world.ack(vec![failed]);
    world.settle();
    world.ack(vec![span(2, 20, 0, at(-20))]);

    let page = spans(&world, Filter::all(), 10, None);
    assert_eq!(ids(&page), [span_id(20), span_id(10)]);
    let (recent, stored) = (&page.data[0], &page.data[1]);
    // A generation that named only the request model.
    assert_eq!(
        (&*stored.summary.model, stored.model_requested()),
        ("", Some("gpt-4o-mini"))
    );
    assert_eq!(
        (stored.status_message(), stored.cost_source()),
        (Some("disk quota exceeded"), Some(CostSource::Calculated))
    );
    assert_eq!(
        (stored.service_name(), stored.service_version()),
        (Some("go-orders-service"), Some("1.4.2"))
    );
    assert_eq!(
        (
            recent.model_requested(),
            recent.status_message(),
            recent.cost_source(),
            recent.service_name(),
            recent.service_version()
        ),
        (None, None, None, None, None)
    );
}

#[test]
fn a_filtered_span_list_reads_the_store_only_and_says_when_that_trails() {
    let mut world = World::new(100);
    let mut failed = span(1, 11, 10, at(-29));
    failed.summary.level = Level::Error;
    world.ack(vec![span(1, 10, 0, at(-30)), failed]);
    world.settle();
    let mut pending = span(2, 21, 20, at(-19));
    pending.summary.level = Level::Error;
    world.ack(vec![span(2, 20, 0, at(-20)), pending]);

    let errors = Filter::Level(vec![Level::Error]);
    let listed = spans(&world, errors.clone(), 10, None);
    assert_eq!(ids(&listed), [span_id(11)]);
    assert_eq!(listed.meta.consistency, Consistency::Lagging);
    world.settle();
    let listed = spans(&world, errors, 10, None);
    assert_eq!(ids(&listed), [span_id(21), span_id(11)]);
    assert_eq!(listed.meta.consistency, Consistency::Strong);

    // Metadata conditions are semi-joined from the payload tier.
    let entry = span(1, 10, 0, at(-30));
    world
        .store
        .insert(TableId::SpanPayload, payload(&entry, "team=search"));
    let tagged = Filter::Metadata {
        key: "team".to_owned(),
        value: "search".to_owned(),
    };
    assert_eq!(ids(&spans(&world, tagged, 10, None)), [span_id(10)]);
    let by_user = Filter::Text(TextField::UserId, vec!["nobody".to_owned()]);
    assert!(spans(&world, by_user, 10, None).data.is_empty());
}

#[test]
fn an_outage_leaves_the_index_answer_partial_and_fails_filtered_lists() {
    let mut world = World::new(100);
    world.ack(vec![span(1, 10, 0, at(-30))]);
    world.settle();
    world.ack(vec![span(2, 20, 0, at(-20))]);
    world.store.set_unavailable(true);
    let page = spans(&world, Filter::all(), 10, None);
    assert_eq!(ids(&page), [span_id(20)]);
    assert!(page.meta.partial);
    assert_eq!(
        page.meta.partial_reason,
        Some(PartialReason::StoreUnavailable)
    );
    let query = SpanListQuery {
        window: window(),
        filter: Filter::Level(vec![Level::Error]),
        limit: None,
        cursor: None,
        order: SpanOrder::StartDesc,
        min_duration_us: None,
    };
    let failed = run(world.service.span_list(&ctx(1), query));
    assert!(
        matches!(failed, Err(QueryServiceError::Store(_))),
        "{failed:?}"
    );
}

/// `has_errors` on the span list keeps the spans whose status or level is `error`, as the shipper counts them, and
/// `false` keeps the others.
#[test]
fn has_errors_keeps_the_spans_whose_status_or_level_is_error() {
    let mut world = World::new(100);
    let mut failed = span(1, 11, 10, at(-29));
    failed.summary.status_code = crucible_records::StatusCode::Error;
    let mut logged = span(1, 12, 10, at(-28));
    logged.summary.level = Level::Error;
    let mut warned = span(1, 13, 10, at(-27));
    warned.summary.level = Level::Warning;
    world.ack(vec![span(1, 10, 0, at(-30)), failed, logged, warned]);
    world.settle();
    assert_eq!(
        ids(&spans(&world, Filter::HasErrors(true), 10, None)),
        [span_id(12), span_id(11)]
    );
    assert_eq!(
        ids(&spans(&world, Filter::HasErrors(false), 10, None)),
        [span_id(13), span_id(10)]
    );
}

fn traces(world: &World, filter: Filter) -> Vec<TraceId> {
    let query = TraceListQuery {
        window: window(),
        filter,
        limit: None,
        cursor: None,
    };
    let page = run(world.service.trace_list(&ctx(1), query)).unwrap();
    page.data.iter().map(|item| item.head.trace_id).collect()
}

#[test]
fn trace_list_filters_on_span_fields_keep_traces_with_a_matching_span() {
    let mut world = World::new(100);
    world.ack(vec![
        span(1, 10, 0, at(-30)),
        typed(span(1, 11, 10, at(-29)), ObservationType::Tool),
    ]);
    world.ack(vec![
        span(2, 20, 0, at(-20)),
        typed(span(2, 21, 20, at(-19)), ObservationType::Generation),
    ]);
    let mut named = span(3, 30, 0, at(-10));
    named.summary.name = Arc::from("Checkout Agent");
    named.summary.user_id = Arc::from("ada");
    world.ack(vec![named]);
    world.settle();
    let tool = Filter::ObservationType(vec![ObservationType::Tool]);
    assert_eq!(traces(&world, tool), [trace(1)]);
    let either = Filter::ObservationType(vec![ObservationType::Tool, ObservationType::Generation]);
    assert_eq!(traces(&world, either), [trace(2), trace(1)]);
    // Head conditions and span conditions together.
    let both = Filter::And(vec![
        Filter::ObservationType(vec![ObservationType::Generation]),
        Filter::Name("span-20".to_owned()),
    ]);
    assert_eq!(traces(&world, both), [trace(2)]);
    assert_eq!(
        traces(&world, Filter::Name("checkout".to_owned())),
        [trace(3)]
    );
    let by_user = Filter::Text(TextField::UserId, vec!["ada".to_owned()]);
    assert_eq!(traces(&world, by_user), [trace(3)]);
    // Metadata, through the payload tier.
    let entry = span(2, 21, 20, at(-19));
    world
        .store
        .insert(TableId::SpanPayload, payload(&entry, "tier=gold"));
    let gold = Filter::Metadata {
        key: "tier".to_owned(),
        value: "gold".to_owned(),
    };
    assert_eq!(traces(&world, gold), [trace(2)]);
    // Metadata and an observation type cannot be evaluated by one table: the request is refused, naming the
    // field.
    let query = TraceListQuery {
        window: window(),
        filter: Filter::And(vec![
            Filter::Metadata {
                key: "tier".to_owned(),
                value: "gold".to_owned(),
            },
            Filter::ObservationType(vec![ObservationType::Tool]),
        ]),
        limit: None,
        cursor: None,
    };
    let refused = run(world.service.trace_list(&ctx(1), query));
    assert_eq!(
        refused,
        Err(QueryServiceError::Validation("observation_type"))
    );
}

#[test]
fn a_quarantined_span_pair_marks_only_the_lists_that_read_spans() {
    let mut world = World::new(100);
    let lsn = world.ack(vec![
        span(1, 10, 0, at(-30)),
        typed(span(1, 11, 10, at(-29)), ObservationType::Tool),
    ]);
    world.ship(lsn);
    world.checkpoint(lsn);
    // A later batch's `span_core` pair is quarantined for the project.
    world.writer.apply(Frame::Quarantine {
        lsn: Lsn::new(lsn.get() + 100),
        pairs: vec![QuarantinedPair {
            batch_seq: Lsn::new(lsn.get() + 50),
            table: TableId::SpanCore,
            partition: PartitionId::date(at(-30).date()),
            reach: QuarantineReach::Projects(vec![project(1)]),
        }],
    });
    world.wal.set_durable(world.index.applied());
    let marked = |filter: Filter| {
        let query = TraceListQuery {
            window: window(),
            filter,
            limit: None,
            cursor: None,
        };
        run(world.service.trace_list(&ctx(1), query))
            .unwrap()
            .meta
            .partial_reason
    };
    // Heads and stats are whole; a list that reads `span_core` for its span conditions is not.
    assert_eq!(marked(Filter::all()), None);
    let tool = Filter::ObservationType(vec![ObservationType::Tool]);
    assert_eq!(marked(tool), Some(PartialReason::Quarantined));
    assert_eq!(
        spans(&world, Filter::all(), 10, None).meta.partial_reason,
        Some(PartialReason::Quarantined)
    );
}

#[test]
fn retention_hides_expired_spans_from_the_store_and_the_index() {
    let mut world = World::new(100);
    let old = NOW.saturating_add_micros(-3 * DAY);
    world.ack(vec![span(1, 10, 0, old)]);
    world.ack(vec![span(2, 20, 0, at(-10))]);
    let wide = TimeWindow::new(NOW.saturating_add_micros(-5 * DAY), NOW).unwrap();
    let keep_one_day = ReadContext::new(
        scoped(1),
        RetentionSettings {
            retention_days: Some(1),
            ..RetentionSettings::default()
        },
        Caller::Session,
    );
    for settled in [false, true] {
        if settled {
            world.settle();
        }
        let query = || SpanListQuery {
            window: wide,
            filter: Filter::all(),
            limit: None,
            cursor: None,
            order: SpanOrder::StartDesc,
            min_duration_us: None,
        };
        let all = run(world.service.span_list(&ctx(1), query())).unwrap();
        assert_eq!(ids(&all), [span_id(20), span_id(10)], "settled: {settled}");
        let kept = run(world.service.span_list(&keep_one_day, query())).unwrap();
        assert_eq!(ids(&kept), [span_id(20)], "settled: {settled}");
    }
}

/// A span of its own trace, `id`, that started at `start` and lasted `duration_us`: the store keeps the duration
/// as `duration_us`, and the recent index has the span's end.
fn lasting(world: &mut World, id: u64, start: Timestamp, duration_us: u64) -> SpanEntry {
    let mut entry = span(id, id, 0, start);
    entry.summary.end_time = start.saturating_add_micros(duration_us as i64);
    world.set_stored_columns(&entry, vec![("duration_us", Value::UInt(duration_us))]);
    entry
}

/// One page of the span list in `order`, of the spans that lasted at least `min_duration_us`.
fn ranked(
    world: &World,
    order: SpanOrder,
    min_duration_us: Option<u64>,
    limit: u32,
    cursor: Option<SpanListCursor>,
) -> Result<SpanListPage, QueryServiceError> {
    let query = SpanListQuery {
        window: window(),
        filter: Filter::all(),
        limit: Some(limit),
        cursor,
        order,
        min_duration_us,
    };
    run(world.service.span_list(&ctx(1), query))
}

/// Every page of the span list in `order`, `limit` spans at a time.
fn every_page(
    world: &World,
    order: SpanOrder,
    min_duration_us: Option<u64>,
    limit: u32,
) -> Vec<SpanId> {
    let (mut seen, mut cursor) = (Vec::new(), None);
    for _ in 0..20 {
        let page = ranked(world, order, min_duration_us, limit, cursor).unwrap();
        assert!(page.data.len() <= limit as usize);
        seen.extend(ids(&page));
        cursor = page.next_cursor;
        if cursor.is_none() {
            assert!(!page.has_more);
            break;
        }
    }
    seen
}

/// `duration_desc` lists the slowest spans first, ties by start time and then by span id, both descending, across
/// pages with no repeat or gap, wherever each span is: in the store, in the recent index (where a span's
/// duration is its end minus its start) or in both. `min_duration_us` keeps the spans that lasted at least that
/// long, in either order.
#[test]
fn spans_rank_slowest_first_across_pages_wherever_they_are() {
    let mut world = World::new(100);
    let stored = vec![
        lasting(&mut world, 1, at(-60), 5_000),
        lasting(&mut world, 2, at(-50), 9_000),
        lasting(&mut world, 3, at(-40), 9_000),
        lasting(&mut world, 4, at(-30), 1_000),
        lasting(&mut world, 9, at(-35), 2_000),
    ];
    world.ack(stored);
    world.settle();
    // Shipped and checkpointed, still inside the visibility grace: in both.
    let both = lasting(&mut world, 5, at(-20), 9_000);
    let lsn = world.ack(vec![both]);
    world.ship(lsn);
    world.checkpoint(lsn);
    let recent = vec![
        lasting(&mut world, 6, at(-10), 7_000),
        lasting(&mut world, 7, at(-5), 9_000),
        lasting(&mut world, 8, at(-1), 300),
        lasting(&mut world, 10, at(-35), 2_000),
    ];
    world.ack(recent);

    let slowest = [7, 5, 3, 2, 6, 1, 10, 9, 4, 8].map(span_id);
    for limit in 1..=4 {
        let listed = every_page(&world, SpanOrder::DurationDesc, None, limit);
        assert_eq!(listed, slowest, "limit {limit}");
    }
    let at_least = |order| every_page(&world, order, Some(5_000), 2);
    assert_eq!(
        at_least(SpanOrder::DurationDesc),
        [7, 5, 3, 2, 6, 1].map(span_id)
    );
    assert_eq!(
        at_least(SpanOrder::StartDesc),
        [7, 6, 5, 3, 2, 1].map(span_id)
    );
    assert_eq!(
        every_page(&world, SpanOrder::StartDesc, None, 3),
        [8, 7, 6, 5, 4, 10, 9, 3, 2, 1].map(span_id)
    );
}

/// A cursor continues only the list it came from: one issued newest first, the slowest first, or under another
/// least duration is refused as `cursor_invalid` by a request in another order or with another bound.
#[test]
fn a_span_list_cursor_opens_only_for_its_own_order_and_least_duration() {
    let mut world = World::new(100);
    let entries = (1..=4)
        .map(|n| lasting(&mut world, n, at(-10 * n as i64), 1_000 * n))
        .collect();
    world.ack(entries);
    world.settle();
    let lists = [
        (SpanOrder::StartDesc, None),
        (SpanOrder::DurationDesc, None),
        (SpanOrder::DurationDesc, Some(2_000)),
        (SpanOrder::StartDesc, Some(2_000)),
    ];
    for (order, min) in lists {
        let first = ranked(&world, order, min, 1, None).unwrap();
        let cursor = first.next_cursor.unwrap();
        assert!(ranked(&world, order, min, 1, Some(cursor)).is_ok());
        for (other, other_min) in lists {
            if (other, other_min) != (order, min) {
                let refused = ranked(&world, other, other_min, 1, Some(cursor));
                assert!(
                    matches!(refused, Err(QueryServiceError::CursorInvalid)),
                    "{order:?} {min:?} as {other:?} {other_min:?}: {refused:?}"
                );
            }
        }
    }
}
