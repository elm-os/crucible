//! The service filter (owner decision R7-filter): on the trace list a condition on the service tests the head span's
//! service, which its `trace_heads` row carries from schema step 0006 on, as a condition on the environment does;
//! on the span list it tests each span's own.

use crucible_plan::{Filter, TextField};
use crucible_query::{SpanListQuery, SpanOrder, TraceListQuery};
use crucible_records::{SpanId, TimeWindow, TraceId};

use crate::world::{DAY, NOW, World, ctx, four_services, run, span_id, trace};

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
    let world = four_services();
    assert_eq!(
        trace_list(&world, Filter::all()),
        [trace(4), trace(3), trace(2), trace(1)]
    );
    assert_eq!(trace_list(&world, orders()), [trace(1)]);
}

/// The span list keeps exactly the spans of the service, also a child span and a span stored before step 0006.
#[test]
fn the_span_list_tests_each_spans_service() {
    let world = four_services();
    assert_eq!(
        span_list(&world, orders()),
        [span_id(40), span_id(31), span_id(10)]
    );
}
