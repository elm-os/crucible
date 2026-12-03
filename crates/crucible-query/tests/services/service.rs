//! The service filter (owner decision R7-filter): on the trace list a condition on the service tests the head span's
//! service, which its `trace_heads` row carries from schema step 0006 on, as a condition on the environment does;
//! on the span list it tests each span's own.

use crucible_plan::{Filter, TextField};
use crucible_query::{SpanListQuery, SpanOrder, TraceListQuery};
use crucible_recent::SpanEntry;
use crucible_records::{HeadKind, Lsn, SpanId, TableId, TimeWindow, Timestamp, TraceId};

use crate::world::{
    DAY, NOW, World, ctx, run, span, span_core_row, span_id, text, trace, trace_head_row,
    trace_stats_rows,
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

/// The spans of the service `go-orders-service`.
fn orders() -> Filter {
    Filter::Text(TextField::ServiceName, vec!["go-orders-service".to_owned()])
}

/// A span of `service`: its `span_core` row names the service, and so does its trace's head row when the span is
/// the head.
fn served(world: &mut World, entry: SpanEntry, service: &str) -> SpanEntry {
    world.set_stored_columns(&entry, vec![("service_name", text(service))]);
    entry
}

/// The rows of a trace stored before schema step 0006: the root span's `span_core` row names `service`, and the
/// trace's `trace_heads` row has no service.
fn stored_before_the_step(world: &World, entry: &SpanEntry, service: &str) {
    let lsn = Lsn::new(900);
    let mut core = span_core_row(entry, lsn, NOW);
    let at = crucible_schema::table(TableId::SpanCore)
        .columns
        .iter()
        .position(|column| column.name == "service_name")
        .unwrap();
    core[at] = text(service);
    world.store.insert(TableId::SpanCore, core);
    world.store.insert(
        TableId::TraceHeads,
        trace_head_row(entry, HeadKind::Root, lsn, NOW),
    );
    for row in trace_stats_rows(std::slice::from_ref(entry), lsn) {
        world.store.insert(TableId::TraceStats, row);
    }
}

/// Four traces in the store:
/// 1. its root span is go-orders-service's;
/// 2. its root span is billing's;
/// 3. its root span is billing's, and its child span 31 is go-orders-service's;
/// 4. stored before step 0006: its root span 40 is go-orders-service's, its head row has no service.
fn four_traces() -> World {
    let mut world = World::new(100);
    let first = served(&mut world, span(1, 10, 0, at(-40)), "go-orders-service");
    let second = served(&mut world, span(2, 20, 0, at(-30)), "billing");
    let third = served(&mut world, span(3, 30, 0, at(-20)), "billing");
    let child = served(&mut world, span(3, 31, 30, at(-19)), "go-orders-service");
    world.ack(vec![first, second, third, child]);
    world.settle();
    stored_before_the_step(&world, &span(4, 40, 0, at(-10)), "go-orders-service");
    world
}

fn trace_list(world: &World, filter: Filter) -> Vec<TraceId> {
    let query = TraceListQuery {
        window: window(),
        filter,
        limit: None,
        cursor: None,
    };
    let page = run(world.service.trace_list(&ctx(1), query)).unwrap();
    page.data.iter().map(|item| item.head.trace_id).collect()
}

fn span_list(world: &World, filter: Filter) -> Vec<SpanId> {
    let query = SpanListQuery {
        window: window(),
        filter,
        limit: None,
        cursor: None,
        order: SpanOrder::StartDesc,
        min_duration_us: None,
    };
    let page = run(world.service.span_list(&ctx(1), query)).unwrap();
    page.data.iter().map(|span| span.summary.span_id).collect()
}

/// The trace list keeps the trace whose head span is the service's, and drops the trace of another service, the
/// trace whose only span of the service is a child, and the trace whose head row has no service.
#[test]
fn the_trace_list_tests_the_head_spans_service() {
    let world = four_traces();
    assert_eq!(
        trace_list(&world, Filter::all()),
        [trace(4), trace(3), trace(2), trace(1)]
    );
    assert_eq!(trace_list(&world, orders()), [trace(1)]);
}

/// The span list keeps exactly the spans of the service, also a child span and a span stored before step 0006.
#[test]
fn the_span_list_tests_each_spans_service() {
    let world = four_traces();
    assert_eq!(
        span_list(&world, orders()),
        [span_id(40), span_id(31), span_id(10)]
    );
}
