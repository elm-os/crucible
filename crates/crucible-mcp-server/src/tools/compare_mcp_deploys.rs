//! `compare_mcp_deploys`: one server's tools in two deploys (contract 9.9 `compare`): calls, errors and latency
//! per tool on each side, and the tools added, removed or listed with a changed schema. A side without calls
//! whose deploy the server did not run in the window is refused, since it would read as a deploy without calls.

use crucible_api_types::Saturation;
use crucible_plan::SourceChoice;
use crucible_query::{CompareSide, Consistency, McpCompareQuery, McpQuery, McpTotals};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::ToolError;
use crate::mcp::{Common, ServerSource, Stats, sources};
use crate::shape::{Meta, fit, meta};
use crate::tools::{Call, Check, Tool};

/// The most deploys the refusal of an unknown deploy lists.
const LISTED: usize = 10;

pub(crate) struct CompareMcpDeploys;

/// The arguments.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Args {
    /// The server whose deploys are compared.
    server: String,
    /// The deploy compared against, as the server's deploys list it.
    baseline_deploy: String,
    /// The deploy compared.
    candidate_deploy: String,
    /// `client` or `server`: the side to read. The two sides are never summed.
    side: String,
    /// The start of a window that holds both deploys, RFC 3339 (inclusive). Required.
    from: String,
    /// The end of the window, RFC 3339 (exclusive). Required; at most the project's maximum window after `from`.
    to: String,
    /// `auto` (default), `sdk`, `proxy` or `otlp`: which capture source the server is read from.
    #[serde(default)]
    source: Option<String>,
    /// Count calls the caller caused (invalid requests) in the measures; false by default.
    #[serde(default)]
    include_caller_faults: Option<bool>,
}

/// One tool on both sides.
#[derive(Clone, Serialize, JsonSchema)]
pub(crate) struct Row {
    /// The tool.
    tool_name: String,
    /// Its calls in the baseline deploy.
    baseline: Stats,
    /// Its calls in the candidate deploy.
    candidate: Stats,
}

/// The compare.
#[derive(Serialize, JsonSchema)]
pub(crate) struct Output {
    /// The server.
    server_name: String,
    /// Each tool called in either deploy, by name.
    tools: Vec<Row>,
    /// Tools the candidate deploy listed and the baseline did not.
    added: Vec<String>,
    /// Tools the baseline deploy listed and the candidate did not.
    removed: Vec<String>,
    /// Tools both listed with a different schema hash.
    changed: Vec<String>,
    /// The capture source the server was read from.
    capture_sources: Vec<ServerSource>,
    /// True when tools were left out to keep the result under 64 KiB.
    truncated: bool,
    /// How complete and how fresh the answer is.
    meta: Meta,
}

impl Tool for CompareMcpDeploys {
    const NAME: &'static str = "compare_mcp_deploys";
    const DESCRIPTION: &'static str = "Compare one MCP server's tools between two of its deploys \
        (`baseline_deploy`, `candidate_deploy`) seen in the window [from, to) on one side (`side`: client or \
        server): per tool the calls, errors, error rate and latency p50, p90 and p99 in microseconds of each \
        deploy, and the tools added, removed or listed with a changed schema. Percentiles are estimates within \
        3.125% of the true value. The deploys of a server are in get_mcp_tool's `deploys` and the REST deploys \
        list; a deploy without calls that the server did not run in the window is refused with the deploys it \
        ran there. `source` and `include_caller_faults` work as in list_mcp_servers. At most 64 KiB per call.";
    type Args = Args;
    type Output = Output;

    async fn call(call: &Call<'_>, args: Args) -> Result<Output, ToolError> {
        let mut check = Check::default();
        if args.server.is_empty() {
            check.error(
                "server",
                "required",
                "give the server whose deploys to compare",
            );
        }
        if args.baseline_deploy == args.candidate_deploy {
            let message =
                "give two different deploys; an empty id is the deploy of unknown version";
            check.error("candidate_deploy", "invalid", message);
        }
        let checked = Common {
            side: &args.side,
            from: &args.from,
            to: &args.to,
            source: args.source.as_deref(),
            include_caller_faults: args.include_caller_faults,
            server: Some(args.server.clone()),
        }
        .check(&mut check);
        check.finish()?;
        let compare = McpCompareQuery {
            query: checked.query(call)?,
            baseline: CompareSide::Deploy(args.baseline_deploy.clone()),
            candidate: CompareSide::Deploy(args.candidate_deploy.clone()),
        };
        let found = call.service.mcp_compare(&call.ctx, &compare).await;
        let found = found.map_err(|e| ToolError::query(&e, call.request_id))?;
        let called = |totals: &McpTotals| totals.calls > 0 || totals.caller_faults > 0;
        let mut silent = Vec::new();
        if !found.tools.iter().any(|t| called(&t.baseline)) {
            silent.push(("baseline_deploy", args.baseline_deploy.as_str()));
        }
        if !found.tools.iter().any(|t| called(&t.candidate)) {
            silent.push(("candidate_deploy", args.candidate_deploy.as_str()));
        }
        if !silent.is_empty() {
            check_deploys(call, &compare.query, &args.server, &silent).await?;
        }
        let mut s = Saturation::default();
        let rows: Vec<Row> = found
            .tools
            .iter()
            .map(|t| Row {
                tool_name: t.tool_name.to_string(),
                baseline: Stats::of(&t.baseline, &mut s),
                candidate: Stats::of(&t.candidate, &mut s),
            })
            .collect();
        let names = |list: &[std::sync::Arc<str>]| -> Vec<String> {
            list.iter().map(ToString::to_string).collect()
        };
        Ok(fit(
            rows,
            |_| {},
            |prefix, cut| Output {
                server_name: args.server.clone(),
                tools: prefix.to_vec(),
                added: names(&found.added),
                removed: names(&found.removed),
                changed: names(&found.changed),
                capture_sources: sources(&found.capture_sources),
                truncated: cut,
                meta: meta(&found.meta),
            },
        ))
    }
}

/// Refuses each side of `sides` (the argument and its deploy) that names a deploy the server did not run in the
/// window. The deploys are those the request's `source` recorded, or the server's best source's when that one
/// recorded none of them. Only a whole read of them (neither partial nor lagging) shows that a deploy is absent.
async fn check_deploys(
    call: &Call<'_>,
    query: &McpQuery,
    server: &str,
    sides: &[(&str, &str)],
) -> Result<(), ToolError> {
    let found = call.service.mcp_deploys(&call.ctx, query).await;
    let mut found = found.map_err(|e| ToolError::query(&e, call.request_id))?;
    if found.deploys.is_empty() && !found.capture_sources.is_empty() {
        let best = McpQuery {
            source: SourceChoice::Auto,
            ..query.clone()
        };
        let read = call.service.mcp_deploys(&call.ctx, &best).await;
        found = read.map_err(|e| ToolError::query(&e, call.request_id))?;
    }
    if found.meta.partial || found.meta.consistency != Consistency::Strong {
        return Ok(());
    }
    // Newest first, each id once: one deploy id can come with several versions or capture sources.
    let mut ids: Vec<&str> = Vec::new();
    for deploy in &found.deploys {
        if !ids.contains(&&*deploy.deploy_id) {
            ids.push(&deploy.deploy_id);
        }
    }
    let mut check = Check::default();
    if ids.is_empty() {
        let message = format!(
            "server {server:?} has no deploys in this window; widen the window, or check the name with \
             list_mcp_servers"
        );
        check.error("server", "unknown", &message);
    } else {
        for (name, id) in sides {
            if !ids.contains(id) {
                check.error(name, "unknown", &unknown_deploy(server, id, &ids));
            }
        }
    }
    check.finish()
}

/// A deploy id in quotes; the empty id is the deploy of unknown version.
fn quote(id: &str) -> String {
    if id.is_empty() {
        "\"\" (unknown version)".to_owned()
    } else {
        format!("{id:?}")
    }
}

/// The refusal of `id`, a deploy the server did not run in the window, listing the deploys it ran there (at least
/// one), newest first, at most [`LISTED`] of them.
fn unknown_deploy(server: &str, id: &str, deploys: &[&str]) -> String {
    let listed: Vec<String> = deploys.iter().take(LISTED).map(|d| quote(d)).collect();
    let more = deploys.len().saturating_sub(LISTED);
    let (list, pick) = match listed.as_slice() {
        [only] if more == 0 => (format!("its deploy in this window is {only}"), "Use it"),
        [first @ .., last] if more == 0 => (
            format!(
                "its deploys in this window are {} and {last}",
                first.join(", ")
            ),
            "Use one of them",
        ),
        _ => (
            format!(
                "its deploys in this window are {} and {more} more",
                listed.join(", ")
            ),
            "Use one of them",
        ),
    };
    let id = quote(id);
    format!(
        "server {server:?} has no deploy {id} in this window; {list}. {pick}, or widen the window to when {id} ran"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(deploys: &[&str]) -> String {
        unknown_deploy("api", "9.9.9", deploys)
    }

    #[test]
    fn the_refusal_lists_the_deploys_newest_first_and_at_most_ten() {
        let head = "server \"api\" has no deploy \"9.9.9\" in this window;";
        let tail = "or widen the window to when \"9.9.9\" ran";
        assert_eq!(
            refusal(&["1.4.2"]),
            format!("{head} its deploy in this window is \"1.4.2\". Use it, {tail}")
        );
        assert_eq!(
            refusal(&["1.4.2", ""]),
            format!(
                "{head} its deploys in this window are \"1.4.2\" and \"\" (unknown version). Use one of them, \
                 {tail}"
            )
        );
        assert_eq!(
            refusal(&["1.4.2", "1.4.1", ""]),
            format!(
                "{head} its deploys in this window are \"1.4.2\", \"1.4.1\" and \"\" (unknown version). Use one \
                 of them, {tail}"
            )
        );
        let eleven: Vec<String> = (0..11).rev().map(|n| format!("1.{n}")).collect();
        let eleven: Vec<&str> = eleven.iter().map(String::as_str).collect();
        assert_eq!(
            refusal(&eleven),
            format!(
                "{head} its deploys in this window are \"1.10\", \"1.9\", \"1.8\", \"1.7\", \"1.6\", \"1.5\", \
                 \"1.4\", \"1.3\", \"1.2\", \"1.1\" and 1 more. Use one of them, {tail}"
            )
        );
    }

    #[test]
    fn the_refusal_quotes_the_ids_it_names() {
        assert_eq!(
            unknown_deploy("api", "", &["1.4.2"]),
            "server \"api\" has no deploy \"\" (unknown version) in this window; its deploy in this window is \
             \"1.4.2\". Use it, or widen the window to when \"\" (unknown version) ran"
        );
        assert!(
            unknown_deploy("a\"pi", "9\"9", &["1"])
                .starts_with("server \"a\\\"pi\" has no deploy \"9\\\"9\" in this window;")
        );
    }
}
