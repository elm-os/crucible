//! The span list (contract 8.7): one page of spans, newest first or the slowest first, under the list filter.

use std::collections::BTreeMap;

use crucible_plan::{Filter, FilterTarget, OrderedSpanListRequest, SpanOrder, ordered_span_list};
use crucible_recent::SpanSummary;
use crucible_records::{Lsn, SpanId, TableId, TimeWindow, Timestamp, TraceId};

use crate::context::{Meta, QueryServiceError, ReadContext};
use crate::cursor::{SpanKey, SpanListCursor};
use crate::heads::page_limit;
use crate::service::{QueryService, lagging_if};
use crate::spans::{TraceSpan, lasted, recent, stored};

/// The tables the span list depends on, for the quarantine rule.
const SPAN_LIST_TABLES: [TableId; 1] = [TableId::SpanCore];

/// A request for one page of the span list.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SpanListQuery {
    /// The window over the spans' start times.
    pub window: TimeWindow,
    /// The filter; [`Filter::all`] for none.
    pub filter: Filter,
    /// The page size; default 50, at most 200.
    pub limit: Option<u32>,
    /// The cursor of the previous page.
    pub cursor: Option<SpanListCursor>,
    /// The order: newest first, the default, or the slowest first.
    pub order: SpanOrder,
    /// Keeps the spans that lasted at least this many microseconds.
    pub min_duration_us: Option<u64>,
}

/// One page of the span list, in its order.
#[derive(Clone, PartialEq, Debug)]
pub struct SpanListPage {
    /// The spans, each with its `span_core` row when the store serves it.
    pub data: Vec<TraceSpan>,
    /// The cursor of the next page, when there is one.
    pub next_cursor: Option<SpanListCursor>,
    /// Whether another page exists.
    pub has_more: bool,
    /// The response metadata.
    pub meta: Meta,
}

/// The order of the list, read backwards: the sort tuple of `order`, then the trace id, which only separates
/// spans that share the tuple.
type Key = (u64, Timestamp, SpanId, TraceId);

/// The key of a span that lasted `duration_us` in `order`. Newest first leaves the duration out (0), so it orders
/// by `(start_time, span_id)`.
fn key(order: SpanOrder, s: &SpanSummary, duration_us: u64) -> Key {
    let lead = match order {
        SpanOrder::StartDesc => 0,
        SpanOrder::DurationDesc => duration_us,
    };
    (lead, s.start_time, s.span_id, s.trace_id)
}

/// The sort tuple of `span` in a span list of `order`: what a cursor that resumes after the span holds.
pub fn span_key(order: SpanOrder, span: &TraceSpan) -> SpanKey {
    let (lead, start_time, span_id, _) = key(order, &span.summary, span.duration_us());
    (lead, start_time, span_id)
}

impl QueryService {
    /// One page of the span list (contract 8.7): a keyset scan of `span_core`, newest first by
    /// `(start_time, span_id)` or the slowest first by `(duration_us, start_time, span_id)`, of the spans that
    /// lasted at least `min_duration_us`, merged with the spans of the recent index that the scan may not return
    /// yet. A span that only the index holds lasted its end minus its start.
    ///
    /// The first page fixes `as_of`; later pages read only spans that arrived by then, from the store and from
    /// the index, so pages do not shift. A cursor continues only a list of its own order and least duration. A
    /// filtered request reads the store only, because the index cannot evaluate every field, and answers
    /// `consistency: lagging` when the index holds matching-window spans that the store may not hold yet. A span
    /// the store returns twice (a client retry) is shown once.
    pub async fn span_list(
        &self,
        ctx: &ReadContext,
        query: SpanListQuery,
    ) -> Result<SpanListPage, QueryServiceError> {
        let mut read = self.read(ctx, "span_list");
        let limit = page_limit(query.limit)?;
        // Every span lasted at least 0 microseconds: that bound is no bound.
        let list = (query.order, query.min_duration_us.filter(|min| *min > 0));
        let (order, min_duration_us) = list;
        let (as_of, after) = match &query.cursor {
            Some(cursor) => {
                let (as_of, last) = cursor.check(ctx.scope, query.window, list)?;
                (as_of, Some(last))
            }
            None => (read.now, None),
        };
        let base = self.consistency();
        // Every entry the index holds for the project: those the store may not hold yet, and those still
        // inside the visibility grace.
        let (entries, state) = self.index.since(ctx.scope, Lsn::ZERO);
        let window = read.clamp.window(TableId::SpanCore, query.window)?;
        let entries: Vec<_> = read
            .retained(entries)?
            .into_iter()
            .filter(|span| {
                let s = &span.summary;
                let (lead, start, span_id, _) = key(order, s, lasted(s));
                window.is_some_and(|window| window.contains(s.start_time))
                    && span.received_at <= as_of
                    && min_duration_us.is_none_or(|min| lasted(s) >= min)
                    && after.is_none_or(|after| (lead, start, span_id) < after)
            })
            .collect();
        let filtered = !query.filter.is_all();
        let left_out = filtered && entries.iter().any(|span| span.lsn > state.watermark);
        // Metadata conditions are evaluated on `span_payload`.
        let tables: &[TableId] = if query.filter.split(FilterTarget::SpanCore).1.is_all() {
            &SPAN_LIST_TABLES
        } else {
            &[TableId::SpanCore, TableId::SpanPayload]
        };

        let request = OrderedSpanListRequest {
            filter: query.filter,
            limit,
            order,
            min_duration_us,
            cursor: after,
            as_of,
        };
        let plan = ordered_span_list(ctx.scope, query.window, &read.clamp, ctx.caller, request);
        let rows = read.rows(plan).await?;
        let read_rows = rows.len();
        let mut merged: BTreeMap<Key, TraceSpan> = BTreeMap::new();
        for span in stored(rows)? {
            merged
                .entry(key(order, &span.summary, span.duration_us()))
                .or_insert(span);
        }
        let from_index = !filtered && !entries.is_empty();
        if !filtered {
            for span in &entries {
                let s = &span.summary;
                merged
                    .entry(key(order, s, lasted(s)))
                    .or_insert_with(|| recent(span));
            }
        }
        let mut data: Vec<(Key, TraceSpan)> = merged.into_iter().rev().collect();
        // The store read one row more than the page; repeats of a span can hide that row in the merge.
        let has_more = data.len() > limit as usize || read_rows > limit as usize;
        data.truncate(limit as usize);
        let meta = read.finish(as_of, lagging_if(base, left_out), state, tables, from_index)?;
        let project_id = ctx.scope.project_id();
        let next_cursor = data.last().filter(|_| has_more).map(|(last, _)| {
            let position: SpanKey = (last.0, last.1, last.2);
            SpanListCursor::from_parts(project_id, query.window, as_of, list, position)
        });
        Ok(SpanListPage {
            data: data.into_iter().map(|(_, span)| span).collect(),
            next_cursor,
            has_more,
            meta,
        })
    }
}
