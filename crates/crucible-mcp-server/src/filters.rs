//! The list filter of `list_traces`, `list_spans` and `search_spans` (contract 8.8 and 12.5): the filter
//! parameters of the REST trace and span lists as one `filter` argument, turned into the REST lists' filter DTO
//! and parsed into the filter AST of `crucible-plan` by the REST API's one conversion. Each member is one condition and all of them
//! must hold; a member with several values holds when any value matches.

use crucible_api::{FilterList, plan_filter};
use crucible_api_types as wire;
use crucible_plan::{Filter, FilterField};
use crucible_query::QueryServiceError;
use crucible_records::RequestId;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::error::{ToolError, field_error};
use crate::tools::Check;

/// Conditions on the rows of a list. Each member is one condition and all of them must hold; a member with
/// several values holds when any of them matches.
#[derive(Deserialize, JsonSchema, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListFilter {
    /// Environments, such as `production`.
    #[serde(default)]
    environment: Vec<String>,
    /// Releases.
    #[serde(default)]
    release: Vec<String>,
    /// Versions.
    #[serde(default)]
    version: Vec<String>,
    /// User ids.
    #[serde(default)]
    user_id: Vec<String>,
    /// Session ids.
    #[serde(default)]
    session_id: Vec<String>,
    /// Services, from each span's resource `service.name`. On list_traces it tests the head span's service.
    #[serde(default)]
    service_name: Vec<String>,
    /// Levels: `debug`, `default`, `warning` or `error`.
    #[serde(default)]
    level: Vec<String>,
    /// Observation types: `span`, `generation`, `event`, `embedding`, `agent`, `tool`, `chain`, `retriever`,
    /// `evaluator` or `guardrail`. On `list_traces` it keeps the traces with a span of one of these types.
    #[serde(default)]
    observation_type: Vec<String>,
    /// Tags; a row with any of them matches.
    #[serde(default)]
    tags: Vec<String>,
    /// Metadata entries as `key=value`, split at the first `=`; each entry must match.
    #[serde(default)]
    metadata: Vec<String>,
    /// Text the name contains, without regard to ASCII case.
    #[serde(default)]
    name: Option<String>,
    /// `true` keeps spans whose status or level is `error`, `false` the others. On list_traces it keeps traces with
    /// at least one such span in the window, and a window with more than 10,000 such traces is refused as too
    /// broad.
    #[serde(default)]
    has_errors: Option<bool>,
}

impl ListFilter {
    /// The filter of `list`, or [`Filter::all`] without one: the REST lists' filter DTO and its one conversion,
    /// so each refusal is the REST list's, recorded on `check` under the member's pointer.
    pub(crate) fn parse(filter: Option<Self>, check: &mut Check, list: FilterList) -> Filter {
        let Some(filter) = filter else {
            return Filter::all();
        };
        let some = |values: Vec<String>| Some(values).filter(|values| !values.is_empty());
        let filter = wire::ListFilter {
            environment: some(filter.environment),
            release: some(filter.release),
            version: some(filter.version),
            level: some(filter.level),
            observation_type: some(filter.observation_type),
            user_id: some(filter.user_id),
            session_id: some(filter.session_id),
            service_name: some(filter.service_name),
            tags: some(filter.tags),
            metadata: some(filter.metadata),
            name: filter.name,
            has_errors: filter.has_errors,
        };
        plan_filter(&filter, list).unwrap_or_else(|problems| {
            for problem in problems {
                let pointer = format!("filter/{}", problem.member);
                check.error(&pointer, problem.code, &problem.message);
            }
            Filter::all()
        })
    }
}

/// A failed read of a filtered list. A refusal of one filter member points at that member and says what to
/// change; any other failure is [`ToolError::query`].
pub(crate) fn list_error(error: &QueryServiceError, request_id: RequestId) -> ToolError {
    match error {
        QueryServiceError::Validation(field)
            if FilterField::ALL
                .iter()
                .any(|known| known.as_str() == *field) =>
        {
            // The filter's conversion refuses `metadata` with `observation_type` on the trace list before any
            // read, as the REST list does; a read that still finds them together answers the same.
            let (member, code, message) = match *field {
                "metadata" | "observation_type" => (
                    "metadata",
                    "conflict",
                    "the trace list cannot combine `metadata` with `observation_type`; drop one of them, or list \
                     spans, which test both on each span",
                ),
                _ => (
                    *field,
                    "unsupported",
                    "this list cannot test this member; drop it",
                ),
            };
            ToolError::validation(vec![field_error(
                &format!("filter/{member}"),
                code,
                message,
            )])
        }
        _ => ToolError::query(error, request_id),
    }
}
