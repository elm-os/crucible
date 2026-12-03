//! The span list (contract 8.7): a keyset scan of `span_core`, newest first or slowest first, under the list
//! filter. A metadata condition is evaluated on `span_payload` and semi-joined in.

use crucible_records::{ProjectScope, SpanId, TableId, TimeWindow, Timestamp};
use crucible_schema::{Column, SpanCoreCol, SpanPayloadCol};

use crate::build::RetentionClamp;
use crate::class::{Caller, QueryClass};
use crate::error::PlanError;
use crate::filter::{Filter, FilterField, FilterTarget};
use crate::literal::Literal;
use crate::node::{ArrivalBounds, DEFAULT_MAX_IDS, Direction, Node, Order, Scan, SemiJoin};
use crate::plan::QueryPlan;
use crate::pred::{CmpOp, Pred};

/// The largest page of the span list.
pub const SPAN_LIST_MAX_LIMIT: u32 = 200;

/// One page of the span list.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SpanListRequest {
    /// The filter; [`Filter::all`] for none.
    pub filter: Filter,
    /// The page size, 1 to [`SPAN_LIST_MAX_LIMIT`].
    pub limit: u32,
    /// The sort tuple `(start_time, span_id)` of the last row of the previous page.
    pub cursor: Option<(Timestamp, SpanId)>,
    /// Fixed by the first page: only spans with `received_at <= as_of` are read, so pages do not shift.
    pub as_of: Timestamp,
}

/// The order of the span list.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum SpanOrder {
    /// Newest first: `(start_time, span_id)` descending.
    #[default]
    StartDesc,
    /// The slowest first: `(duration_us, start_time, span_id)` descending.
    DurationDesc,
}

/// One page of the span list in an order of its own, kept to the spans that lasted at least a bound.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OrderedSpanListRequest {
    /// The filter; [`Filter::all`] for none.
    pub filter: Filter,
    /// The page size, 1 to [`SPAN_LIST_MAX_LIMIT`].
    pub limit: u32,
    /// The order.
    pub order: SpanOrder,
    /// Keeps the spans whose `duration_us` is at least this.
    pub min_duration_us: Option<u64>,
    /// The tuple `(duration_us, start_time, span_id)` of the last row of the previous page. Newest first
    /// resumes after its `(start_time, span_id)`.
    pub cursor: Option<(u64, Timestamp, SpanId)>,
    /// Fixed by the first page: only spans with `received_at <= as_of` are read, so pages do not shift.
    pub as_of: Timestamp,
}

/// The span list: every column of `span_core` for the spans that match the filter, ordered by
/// `(start_minute, start_time, span_id)` descending, which is `(start_time, span_id)` descending read along the
/// sort key. The scan reads one row more than the page, which tells the caller whether another page exists.
///
/// Conditions on `metadata` are evaluated on `span_payload`: they must be top-level conjuncts of the filter
/// (not under `or` or `not` with a condition on another field), and the plan is then a semi-join that is
/// refused as too broad when more than [`DEFAULT_MAX_IDS`] payload rows of the window match them.
pub fn span_list(
    scope: ProjectScope,
    window: TimeWindow,
    clamp: &RetentionClamp,
    caller: Caller,
    request: SpanListRequest,
) -> Result<Option<QueryPlan>, PlanError> {
    let request = OrderedSpanListRequest {
        filter: request.filter,
        limit: request.limit,
        order: SpanOrder::StartDesc,
        min_duration_us: None,
        cursor: request
            .cursor
            .map(|(start_time, span_id)| (0, start_time, span_id)),
        as_of: request.as_of,
    };
    ordered_span_list(scope, window, clamp, caller, request)
}

/// The span list in `request.order`, of the spans whose `duration_us` is at least `request.min_duration_us`;
/// newest first it is [`span_list`] with that bound. The slowest first are a scan of `span_core` ordered by
/// `(duration_us, start_time, span_id)` descending, resuming after that tuple of the last row: no sort key leads
/// with the duration, so the server reads every row of the window that the filter and the bound keep.
pub fn ordered_span_list(
    scope: ProjectScope,
    window: TimeWindow,
    clamp: &RetentionClamp,
    caller: Caller,
    request: OrderedSpanListRequest,
) -> Result<Option<QueryPlan>, PlanError> {
    if request.limit == 0 || request.limit > SPAN_LIST_MAX_LIMIT {
        return Err(PlanError::Limit);
    }
    let (core, payload) = request.filter.split(FilterTarget::SpanCore);
    let mut pred = core.pred(FilterTarget::SpanCore)?;
    if let Some(min) = request.min_duration_us {
        let lasted = Pred::cmp(SpanCoreCol::DurationUs, CmpOp::Ge, min);
        pred = match pred {
            Pred::And(mut parts) => {
                parts.push(lasted);
                Pred::And(parts)
            }
            other => Pred::And(vec![other, lasted]),
        };
    }
    let lead = match request.order {
        SpanOrder::StartDesc => SpanCoreCol::StartMinute,
        SpanOrder::DurationDesc => SpanCoreCol::DurationUs,
    };
    let by = [lead, SpanCoreCol::StartTime, SpanCoreCol::SpanId];
    let mut scan = Scan::new(TableId::SpanCore, SpanCoreCol::ALL.iter().copied(), pred)?
        .ordered(Order::by(by, Direction::Desc))?
        .limited(request.limit + 1)?
        .arrived(ArrivalBounds {
            as_of: Some(request.as_of),
            since: None,
        })?;
    if let Some((duration_us, start_time, span_id)) = request.cursor {
        let lead = match request.order {
            SpanOrder::StartDesc => start_time.floor_minute().into(),
            SpanOrder::DurationDesc => Literal::from(duration_us),
        };
        scan = scan.after(vec![lead, start_time.into(), Literal::from(span_id)])?;
    }
    let root = if payload.is_all() {
        Node::Scan(scan)
    } else {
        if payload.unsupported(FilterTarget::SpanPayload).is_some() {
            return Err(PlanError::UnsupportedFilter {
                field: FilterField::Metadata.as_str(),
                target: "a span list condition under `or` or `not` with another field",
            });
        }
        let ids = Scan::new(
            TableId::SpanPayload,
            [SpanPayloadCol::SpanId],
            payload.pred(FilterTarget::SpanPayload)?,
        )?;
        Node::SemiJoin(SemiJoin::new(
            scan,
            SpanCoreCol::SpanId,
            Node::Scan(ids),
            DEFAULT_MAX_IDS,
        )?)
    };
    clamp.plan(scope, window, caller.class(QueryClass::List), root)
}
