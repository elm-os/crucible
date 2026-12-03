//! `list_spans`: one page of the span list (contract 8.7), newest first or the slowest first, under the filter of
//! the REST span list (contract 12.5).

use crucible_api_types::ProblemCode;
use crucible_query::{QueryServiceError, SpanListCursor, SpanListQuery, SpanOrder};
use crucible_records::RequestId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ToolError;
use crate::filters::{ListFilter, list_error};
use crate::shape::{Meta, SpanListRow, fit, meta};
use crate::tools::{Call, Check, Tool, check_window};
use crucible_api::FilterList;

/// The most spans one call returns.
const MAX_ROWS: u32 = 50;

pub(crate) struct ListSpans;

/// The arguments.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Args {
    /// The start of the window, RFC 3339 (inclusive). Required: get_data_bounds gives the range with data.
    from: String,
    /// The end of the window, RFC 3339 (exclusive). Required; at most the project's maximum window after `from`.
    to: String,
    /// Keeps only the spans that match; each condition tests the span's own value.
    #[serde(default)]
    filter: Option<ListFilter>,
    /// Spans per page, from 1 to 50; 50 when absent.
    #[serde(default)]
    limit: Option<u32>,
    /// The `next_cursor` of the previous page, with the same `from`, `to`, `filter`, `order` and
    /// `min_duration_us`.
    #[serde(default)]
    cursor: Option<String>,
    /// `start_desc` (newest first, the default) or `duration_desc` (the slowest first).
    #[serde(default)]
    order: Option<String>,
    /// Keeps spans that lasted at least this many microseconds.
    #[serde(default)]
    min_duration_us: Option<u64>,
}

/// One page of spans, in the order asked for.
#[derive(Serialize, JsonSchema)]
pub(crate) struct Output {
    /// The spans that started in the window.
    data: Vec<SpanListRow>,
    /// Pass it as `cursor`, with the same `from`, `to`, `filter`, `order` and `min_duration_us`, for the next
    /// page; null on the last page.
    next_cursor: Option<String>,
    /// Whether another page exists.
    has_more: bool,
    /// True when this page was cut to keep the result under 64 KiB; `next_cursor` continues after its last span.
    truncated: bool,
    /// How complete and how fresh the page is.
    meta: Meta,
}

/// The order `order` names; an order other than the two is an argument error.
fn order(text: Option<&str>, check: &mut Check) -> SpanOrder {
    match text {
        None | Some("start_desc") => SpanOrder::StartDesc,
        Some("duration_desc") => SpanOrder::DurationDesc,
        Some(_) => {
            check.error(
                "order",
                "invalid_value",
                "`order` is `start_desc` (the default) or `duration_desc`",
            );
            SpanOrder::StartDesc
        }
    }
}

/// A failed read. The slowest spans come from a sort of every span the window and the filter keep, so a read the
/// store refuses as too broad or that runs out of time says how to narrow it, `min_duration_us` included.
fn read_error(order: SpanOrder, error: &QueryServiceError, request_id: RequestId) -> ToolError {
    let failed = list_error(error, request_id);
    if order == SpanOrder::StartDesc {
        return failed;
    }
    match ProblemCode::parse(error.problem_code()) {
        Some(ProblemCode::QueryTooBroad) => failed.with_detail(
            "the query reads more rows than agent reads may; narrow the window, or set a larger \
             `min_duration_us`",
        ),
        Some(ProblemCode::QueryTimeout) => failed.with_detail(
            "the query exceeded the time limit of agent reads; narrow the window, set a larger \
             `min_duration_us` or lower `limit`",
        ),
        _ => failed,
    }
}

impl Tool for ListSpans {
    const NAME: &'static str = "list_spans";
    const DESCRIPTION: &'static str = "List the project's spans that started in the window [from, to), newest \
        first, across traces: trace and span ids, name, the service that sent the span and its version, \
        observation type, status, the first 1,024 bytes of the status message, level, duration, model, requested \
        model, environment, user, session, cost and where it came from, and tokens. `filter` narrows the list by \
        environment, release, version, user, session, level, observation type, tags, metadata or name; each \
        condition tests the span's own value. `order: \"duration_desc\"` lists the slowest spans first, and \
        `min_duration_us` keeps spans at least that long; with the filter `{\"observation_type\": [\"tool\"]}` \
        that ranks tool spans by latency. At most 50 spans and 64 KiB per call; pass `next_cursor` back as \
        `cursor` for more, with the same window, filter, order and min_duration_us. Read a span's trace with \
        get_trace, and its full input or output with get_span_payload.";
    type Args = Args;
    type Output = Output;

    async fn call(call: &Call<'_>, args: Args) -> Result<Output, ToolError> {
        let mut check = Check::default();
        let window = check.window(&args.from, &args.to);
        let limit = check.limit(args.limit, MAX_ROWS, MAX_ROWS);
        let filter = ListFilter::parse(args.filter, &mut check, FilterList::Spans);
        let order = order(args.order.as_deref(), &mut check);
        check.finish()?;
        let Some(window) = window else {
            return Err(ToolError::validation(Vec::new()));
        };
        check_window(window, call.settings.max_window_days)?;
        // Every span lasted at least 0 microseconds: that bound is no bound.
        let list = (order, args.min_duration_us.filter(|min| *min > 0));
        let cursor = args
            .cursor
            .map(|text| call.cursors.open_spans(&text, window, &filter))
            .transpose()
            .map_err(ToolError::cursor)?;
        let query = SpanListQuery {
            window,
            filter: filter.clone(),
            limit: Some(limit),
            cursor,
            order,
            min_duration_us: list.1,
        };
        let page = call.service.span_list(&call.ctx, query).await;
        let page = page.map_err(|e| read_error(order, &e, call.request_id))?;
        // A cut page resumes after its last span, with the `as_of` that the first page fixed.
        let (project_id, as_of) = (call.cursors.project_id, page.meta.as_of);
        let seal = |cursor: &SpanListCursor| call.cursors.seal_spans(cursor, &filter);
        Ok(fit(
            SpanListRow::rows(&page, order),
            |_| {},
            |prefix, cut| Output {
                data: prefix.iter().map(|(_, row)| row.clone()).collect(),
                next_cursor: match prefix.last() {
                    Some((last, _)) if cut => Some(seal(&SpanListCursor::from_parts(
                        project_id, window, as_of, list, *last,
                    ))),
                    _ => page.next_cursor.as_ref().map(seal),
                },
                has_more: cut || page.has_more,
                truncated: cut,
                meta: meta(&page.meta),
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use crucible_env::QueryError;

    use super::*;

    /// A read of the slowest spans that the store refuses as too broad, or that runs out of time, says to set a
    /// larger `min_duration_us`; newest first keeps the words every list uses.
    #[test]
    fn a_broad_or_slow_ranking_says_to_set_a_larger_least_duration() {
        let id = RequestId::from_bytes([1; 16]);
        let broad = QueryServiceError::Store(QueryError::TooBroad);
        let slow = QueryServiceError::Store(QueryError::Timeout);
        assert_eq!(
            read_error(SpanOrder::DurationDesc, &broad, id),
            ToolError::new(
                ProblemCode::QueryTooBroad,
                "the query reads more rows than agent reads may; narrow the window, or set a larger \
                 `min_duration_us`"
            )
        );
        assert_eq!(
            read_error(SpanOrder::DurationDesc, &slow, id),
            ToolError::new(
                ProblemCode::QueryTimeout,
                "the query exceeded the time limit of agent reads; narrow the window, set a larger \
                 `min_duration_us` or lower `limit`"
            )
        );
        for error in [broad, slow, QueryServiceError::CursorInvalid] {
            let newest = read_error(SpanOrder::StartDesc, &error, id);
            assert_eq!(newest, list_error(&error, id));
        }
        let gone = QueryServiceError::CursorInvalid;
        assert_eq!(
            read_error(SpanOrder::DurationDesc, &gone, id),
            list_error(&gone, id)
        );
    }
}
