//! One list filter, refused alike by every surface that takes it (contracts 8.8 and 12.5): the REST trace and span
//! lists as query parameters, REST search as its `filters`, and the MCP server's `list_traces` and `list_spans` as
//! their `filter`. Each refusal names the same member with the same code, under the pointer of the surface's own
//! frame: the query parameter, `/filters/<member>` in a search body, `/filter/<member>` in a tool's arguments.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use crucible_api::StaticProjectSettings;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;

use crate::world::{NOW, World, four_services, project, span, trace};
use crate::{Client, cursor_keys, key, keys, mcp, run};

const DAY: i64 = 86_400_000_000;

/// The member and the code of each field error of a refusal, the pointer's frame (`prefix`) taken off.
fn refusals(problem: &Value, prefix: &str) -> Vec<(String, String)> {
    assert_eq!(problem["code"], "validation_failed", "{problem:#}");
    problem["errors"]
        .as_array()
        .unwrap_or_else(|| panic!("{problem:#}"))
        .iter()
        .map(|error| {
            let pointer = error["pointer"].as_str().unwrap();
            let member = pointer
                .strip_prefix(prefix)
                .unwrap_or_else(|| panic!("{pointer} is not under {prefix}"));
            (
                member.to_owned(),
                error["code"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

async fn rest(router: &Router, request: Request<Body>) -> Value {
    let response = router.clone().oneshot(request).await.unwrap();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

/// A REST list request with the filter as query parameters, each value of a list once.
async fn rest_list(router: &Router, list: &str, filter: &Value) -> Value {
    let (from, to) = (
        NOW.saturating_add_micros(-DAY),
        NOW.saturating_add_micros(DAY),
    );
    let mut query = format!("from={from}&to={to}");
    for (member, values) in filter.as_object().unwrap() {
        for value in values.as_array().unwrap() {
            query.push_str(&format!("&{member}={}", value.as_str().unwrap()));
        }
    }
    let uri = format!("/api/v1/projects/{}/{list}?{query}", project(1));
    let request = Request::get(uri)
        .header("authorization", format!("Bearer {}", key(1)))
        .body(Body::empty())
        .unwrap();
    rest(router, request).await
}

async fn rest_search(router: &Router, filter: &Value) -> Value {
    let body = json!({
        "query": "refund",
        "from": NOW.saturating_add_micros(-DAY).to_string(),
        "to": NOW.saturating_add_micros(DAY).to_string(),
        "filters": filter,
    });
    let request = Request::post(format!("/api/v1/projects/{}/search", project(1)))
        .header("authorization", format!("Bearer {}", key(1)))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    rest(router, request).await
}

fn arguments(filter: &Value) -> Value {
    json!({
        "from": NOW.saturating_add_micros(-DAY).to_string(),
        "to": NOW.saturating_add_micros(DAY).to_string(),
        "filter": filter,
    })
}

#[test]
fn one_invalid_filter_is_refused_alike_by_every_surface() {
    run(|env| async move {
        let world = World::new(10);
        let api = crucible_api::router_without_store(
            &env,
            keys(&env),
            Arc::new(StaticProjectSettings::default()),
            cursor_keys(),
        );
        let server = mcp(&env, &world);
        let mut client = Client::modern(&server, &key(1));
        let pair = |member: &str, code: &str| (member.to_owned(), code.to_owned());

        // Refused wherever the filter is taken: a level or a type that does not exist, a metadata entry without
        // `key=value`, and a list of too many values.
        let tags: Vec<String> = (0..101).map(|n| format!("t{n}")).collect();
        let everywhere = [
            (json!({ "level": ["loud"] }), pair("level", "invalid_value")),
            (
                json!({ "observation_type": ["llm"] }),
                pair("observation_type", "invalid_value"),
            ),
            (
                json!({ "metadata": ["team"] }),
                pair("metadata", "invalid_value"),
            ),
            (json!({ "tags": tags }), pair("tags", "too_many_values")),
        ];
        for (filter, expected) in everywhere {
            let answers = [
                refusals(&rest_list(&api, "traces", &filter).await, "/"),
                refusals(&rest_list(&api, "spans", &filter).await, "/"),
                refusals(&rest_search(&api, &filter).await, "/filters/"),
                refusals(
                    &client.error("list_traces", arguments(&filter)).await,
                    "/filter/",
                ),
                refusals(
                    &client.error("list_spans", arguments(&filter)).await,
                    "/filter/",
                ),
            ];
            for answer in answers {
                assert_eq!(answer, std::slice::from_ref(&expected), "{filter}");
            }
        }

        // Refused by the trace list alone, which keeps traces by one span table and tests at most 20 tags; the
        // span list, search and `list_spans` test each span and take them.
        let tags: Vec<String> = (0..21).map(|n| format!("t{n}")).collect();
        let traces_only = [
            (
                json!({ "metadata": ["plan=pro"], "observation_type": ["tool"] }),
                pair("metadata", "conflict"),
            ),
            (json!({ "tags": tags }), pair("tags", "too_many_values")),
        ];
        for (filter, expected) in traces_only {
            let answers = [
                refusals(&rest_list(&api, "traces", &filter).await, "/"),
                refusals(
                    &client.error("list_traces", arguments(&filter)).await,
                    "/filter/",
                ),
            ];
            for answer in answers {
                assert_eq!(answer, std::slice::from_ref(&expected), "{filter}");
            }
            // Past the filter, a server without a store answers that it has none.
            let spans = rest_list(&api, "spans", &filter).await;
            assert_eq!(spans["code"], "telemetry_store_unavailable", "{spans:#}");
            let found = rest_search(&api, &filter).await;
            assert_eq!(found["code"], "telemetry_store_unavailable", "{found:#}");
            let listed = client.output("list_spans", arguments(&filter)).await;
            assert!(listed["data"].is_array(), "{listed:#}");
        }
    });
}

/// The service member keeps on `list_traces` the traces whose head span is the service's, as the REST trace list
/// does, and on `list_spans` every span of the service; each trace row carries its head span's service.
#[test]
fn the_service_member_tests_the_head_span_of_a_trace_and_each_span() {
    run(|env| async move {
        let world = four_services();
        let server = mcp(&env, &world);
        let mut client = Client::modern(&server, &key(1));
        let orders = json!({ "service_name": ["go-orders-service"] });
        let ids = |page: &Value, name: &str| -> Vec<String> {
            page["data"]
                .as_array()
                .unwrap_or_else(|| panic!("{page:#}"))
                .iter()
                .map(|row| row[name].as_str().unwrap().to_owned())
                .collect()
        };

        let traces = client.output("list_traces", arguments(&orders)).await;
        assert_eq!(ids(&traces, "trace_id"), [trace(1).to_string()]);
        assert_eq!(traces["data"][0]["service_name"], "go-orders-service");
        let spans = client.output("list_spans", arguments(&orders)).await;
        assert_eq!(
            ids(&spans, "span_id"),
            ["0000000000000028", "000000000000001f", "000000000000000a"]
        );
        let all = client.output("list_traces", arguments(&json!({}))).await;
        assert_eq!(
            ids(&all, "service_name"),
            ["", "billing", "billing", "go-orders-service"]
        );
    });
}

/// `has_errors` on `list_traces` keeps the traces with a failed span, a child's included, and `false` the others.
#[test]
fn list_traces_keeps_the_traces_with_a_failed_span() {
    run(|env| async move {
        let mut world = World::new(100);
        let at = |ms: i64| NOW.saturating_add_micros(-ms * 1_000);
        let mut failed = span(1, 11, 10, at(29));
        failed.summary.status_code = crucible_records::StatusCode::Error;
        world.ack(vec![span(1, 10, 0, at(30)), failed]);
        world.ack(vec![span(2, 20, 0, at(20)), span(2, 21, 20, at(19))]);
        world.settle();
        let server = mcp(&env, &world);
        let mut client = Client::modern(&server, &key(1));
        let traces = |page: &Value| -> Vec<String> {
            page["data"]
                .as_array()
                .unwrap_or_else(|| panic!("{page:#}"))
                .iter()
                .map(|row| row["trace_id"].as_str().unwrap().to_owned())
                .collect()
        };
        let failing = json!({ "has_errors": true });
        let found = client.output("list_traces", arguments(&failing)).await;
        assert_eq!(traces(&found), [trace(1).to_string()]);
        let clean = json!({ "has_errors": false });
        let found = client.output("list_traces", arguments(&clean)).await;
        assert_eq!(traces(&found), [trace(2).to_string()]);
    });
}
