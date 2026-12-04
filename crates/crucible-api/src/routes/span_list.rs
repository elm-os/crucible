//! `GET projects/{project_id}/spans`: the span list (contract 8.7 and 12.6).

use axum::extract::State;
use axum::http::Uri;
use axum::routing::get;
use axum::{Json, Router};
use crucible_api_types as wire;
use crucible_api_types::{
    MAX_SAFE_INTEGER, Problem, ProblemCode, Saturation, SpanListPage, SpanListParams,
    usd_from_nanos,
};
use crucible_plan::{Filter, SPAN_LIST_MAX_LIMIT};
use crucible_query as query;
use crucible_query::{QueryServiceError, SpanListQuery, SpanOrder};
use crucible_records::{RequestId, SpanId};
use utoipa::OpenApi;

use super::cursor_invalid;
use crate::access::{ApiState, Project};
use crate::convert::{meta, micros_between};
use crate::cursor::Cursors;
use crate::filters::{FilterList, list_filter};
use crate::params::{Params, check_window};
use crate::problem::ApiError;

/// The group's routes, relative to the base path.
pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/projects/{project_id}/spans", get(list_spans))
}

/// The OpenAPI paths of the group.
#[derive(OpenApi)]
#[openapi(paths(list_spans))]
pub(super) struct Paths;

/// List spans
///
/// The spans that started in the window, newest first or, with `order=duration_desc`, the slowest first, under
/// the filter parameters, each of which tests the span's own value. A cursor works only with the window, filters,
/// order and least duration it was issued for.
#[utoipa::path(
    get,
    path = "/api/v1/projects/{project_id}/spans",
    operation_id = "list_spans",
    tag = "traces",
    params(("project_id" = String, Path, description = "The project id (a UUID)."), SpanListParams),
    responses(
        (status = 200, description = "One page of spans.", body = SpanListPage),
        (status = 400, description = "`cursor_invalid`.", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "`unauthenticated`.", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "`not_found`: the key cannot see the project.", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "`validation_failed`, `query_too_broad` or `query_memory_exceeded`.", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "`telemetry_store_unavailable`.", body = Problem, content_type = "application/problem+json"),
        (status = 504, description = "`query_timeout`.", body = Problem, content_type = "application/problem+json"),
    ),
    security(("project_key" = [])),
)]
pub(crate) async fn list_spans(
    State(state): State<ApiState>,
    project: Project,
    uri: Uri,
) -> Result<Json<SpanListPage>, ApiError> {
    let rid = project.request_id;
    let mut params = Params::new(rid, &uri)?;
    let window = params.window();
    let limit = params.limit(SPAN_LIST_MAX_LIMIT);
    let page = params.optional("cursor");
    let filter = list_filter(&mut params, FilterList::Spans);
    let order = match params.optional("order").as_deref() {
        None | Some("start_desc") => SpanOrder::StartDesc,
        Some("duration_desc") => SpanOrder::DurationDesc,
        Some(_) => {
            let message = "`order` is `start_desc` (the default) or `duration_desc`";
            params.error("order", "invalid_value", message);
            SpanOrder::StartDesc
        }
    };
    let least = params.optional("min_duration_us");
    let min_duration_us = least.and_then(|text| match text.parse::<u64>() {
        Ok(micros) if micros <= MAX_SAFE_INTEGER => Some(micros),
        _ => {
            let message = format!("expected an integer from 0 to {MAX_SAFE_INTEGER}");
            params.error("min_duration_us", "out_of_range", &message);
            None
        }
    });
    params.finish()?;
    let Some(window) = window else {
        return Err(ApiError::validation(rid, Vec::new()));
    };
    check_window(rid, window, project.settings.max_window_days)?;
    let cursors = state.cursors(&project);
    let cursor = page.map(|text| cursors.open_span_page(&text, window, &filter));
    let cursor = cursor.transpose().map_err(cursor_invalid(rid))?;
    let service = state.service(rid)?;
    let query = SpanListQuery {
        window,
        filter: filter.clone(),
        limit,
        cursor,
        order,
        min_duration_us,
    };
    let page = service.span_list(&project.ctx, query).await;
    let page = page.map_err(|e| read_error(rid, order, &e))?;
    Ok(Json(span_page(&page, &cursors, &filter)))
}

/// A failed read. The slowest spans come from a sort of every span the window and the filter keep, so a read the
/// store refuses as too broad says how to narrow it, `min_duration_us` included.
fn read_error(rid: RequestId, order: SpanOrder, error: &QueryServiceError) -> ApiError {
    let failed = ApiError::query(rid, error);
    match ProblemCode::parse(error.problem_code()) {
        Some(ProblemCode::QueryTooBroad) if order == SpanOrder::DurationDesc => ApiError::new(
            rid,
            ProblemCode::QueryTooBroad,
            "the query reads too much; narrow the window, or set a larger min_duration_us",
        ),
        _ => failed,
    }
}

fn span_page(
    page: &query::SpanListPage,
    cursors: &Cursors<'_>,
    filter: &Filter,
) -> wire::SpanListPage {
    wire::SpanListPage {
        data: page
            .data
            .iter()
            .map(|span| {
                let summary = &span.summary;
                let mut s = Saturation::default();
                wire::SpanListItem {
                    trace_id: summary.trace_id.to_string(),
                    span_id: summary.span_id.to_string(),
                    parent_span_id: (summary.parent_span_id != SpanId::ZERO)
                        .then(|| summary.parent_span_id.to_string()),
                    name: summary.name.to_string(),
                    service_name: span.service_name().map(str::to_owned),
                    service_version: span.service_version().map(str::to_owned),
                    observation_type: summary.observation_type.into(),
                    start_time: summary.start_time.to_string(),
                    duration_us: s.u64(micros_between(summary.start_time, summary.end_time)),
                    status_code: summary.status_code.into(),
                    status_message: span.status_message().map(str::to_owned),
                    level: summary.level.into(),
                    model: summary.model.to_string(),
                    model_requested: span.model_requested().map(str::to_owned),
                    environment: summary.environment.to_string(),
                    user_id: summary.user_id.to_string(),
                    session_id: summary.session_id.to_string(),
                    total_cost_usd: usd_from_nanos(summary.total_cost_nusd.nanos()),
                    cost_source: span.cost_source().map(Into::into),
                    total_tokens: s.u64(summary.total_tokens),
                    saturated: s.saturated(),
                }
            })
            .collect(),
        next_cursor: page
            .next_cursor
            .as_ref()
            .map(|c| cursors.seal_span_page(c, filter)),
        has_more: page.has_more,
        meta: meta(&page.meta),
    }
}

#[cfg(test)]
mod tests {
    use crucible_env::QueryError;

    use super::*;

    /// A read of the slowest spans that the store refuses as too broad says to set a larger `min_duration_us`; a
    /// list newest first keeps the words every list uses.
    #[test]
    fn a_broad_ranking_says_to_set_a_larger_least_duration() {
        let rid = RequestId::from_bytes([1; 16]);
        let broad = QueryServiceError::Store(QueryError::TooBroad);
        assert_eq!(
            read_error(rid, SpanOrder::DurationDesc, &broad),
            ApiError::new(
                rid,
                ProblemCode::QueryTooBroad,
                "the query reads too much; narrow the window, or set a larger min_duration_us",
            )
        );
        for error in [broad, QueryServiceError::CursorInvalid] {
            assert_eq!(
                read_error(rid, SpanOrder::StartDesc, &error),
                ApiError::query(rid, &error)
            );
        }
    }
}
