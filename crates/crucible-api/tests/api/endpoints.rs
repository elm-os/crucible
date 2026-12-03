//! Each endpoint's success shape (with snapshots of its JSON), paging and live-tail cursors, and the `meta`
//! object when the store is down or stage B lags (contract 8.6 to 8.8 and 12.4).

use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::{Value, json};

use crate::world::{GRACE, NOW, World, failed_generation, span, text, trace};
use crate::{api, api_without_store, get, other_key, path, run, send, window};

const SECOND: i64 = 1_000_000;
const HOUR: i64 = 3_600 * SECOND;
const DAY: i64 = 24 * HOUR;

fn ago(seconds: i64) -> crucible_records::Timestamp {
    NOW.saturating_add_micros(-seconds * SECOND)
}

/// The window of every list request here: the day before [`NOW`] and the hour after it.
fn day() -> String {
    window(
        NOW.saturating_add_micros(-DAY),
        NOW.saturating_add_micros(HOUR),
    )
}

fn traces_uri(extra: &str) -> String {
    format!("{}?{}{extra}", path(1, "/traces"), day())
}

/// Lets the grace pass once more, so the index evicts what the store serves.
fn forget_settled(world: &mut World) {
    world.clock.advance(GRACE);
    world.writer.maintain();
}

/// Trace 1 is served by the store only: root 10 (sent by go-orders-service 1.4.2) with children 11 and 12 (a
/// failed generation of the same service), and 13 under 11. Trace 2 is only in the recent index: root 20 and its
/// child 21.
fn two_traces() -> World {
    let mut world = World::new(100);
    let root = span(1, 10, 0, ago(60));
    world.set_stored_columns(
        &root,
        vec![
            ("service_name", text("go-orders-service")),
            ("service_version", text("1.4.2")),
        ],
    );
    let failed = failed_generation(&mut world, 1, 12, 10, ago(58));
    world.ack(vec![
        root,
        span(1, 11, 10, ago(59)),
        failed,
        span(1, 13, 11, ago(57)),
    ]);
    world.settle();
    forget_settled(&mut world);
    world.ack(vec![span(2, 20, 0, ago(30)), span(2, 21, 20, ago(29))]);
    world
}

fn ids(list: &Value, field: &str) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|item| item[field].as_str().unwrap().to_owned())
        .collect()
}

fn assert_whole(body: &Value) {
    assert_eq!(body["meta"]["partial"], false, "{body:#}");
    assert_eq!(body["meta"]["consistency"], "strong", "{body:#}");
    assert!(body["meta"].get("partial_reason").is_none(), "{body:#}");
}

#[test]
fn every_endpoint_answers_with_its_wire_shape() {
    run(|env| async move {
        let world = two_traces();
        let api = api(&env, &world);

        let list = get(&api, &traces_uri("")).await;
        assert_eq!(list.status, StatusCode::OK, "{:#}", list.body);
        assert_eq!(list.header("content-type"), Some("application/json"));
        assert_eq!(
            ids(&list.body["data"], "trace_id"),
            [trace(2).to_string(), trace(1).to_string()]
        );
        assert_eq!(list.body["has_more"], false);
        assert_eq!(list.body["next_cursor"], Value::Null);
        assert!(
            list.body["head_cursor"]
                .as_str()
                .unwrap()
                .starts_with("v1.test.")
        );
        assert!(list.body.get("new_count").is_none());
        assert_whole(&list.body);
        insta::assert_snapshot!("list_traces", list.pretty());

        let detail = get(&api, &path(1, &format!("/traces/{}", trace(1)))).await;
        assert_eq!(detail.status, StatusCode::OK, "{:#}", detail.body);
        assert_eq!(detail.body["span_count"], 4);
        assert_eq!(detail.body["paged"], false);
        let spans = &detail.body["spans"];
        assert_eq!(
            ids(spans, "span_id"),
            [
                "000000000000000a",
                "000000000000000b",
                "000000000000000c",
                "000000000000000d"
            ]
        );
        assert_eq!(spans[0]["parent_span_id"], Value::Null);
        assert_eq!(spans[3]["parent_span_id"], "000000000000000b");
        assert_eq!(spans[0]["child_count"], Value::Null);
        // What only the store keeps: the failed generation's status message and cost source, and an empty
        // message on a span that set none.
        assert_eq!(spans[2]["status_message"], "disk quota exceeded");
        assert_eq!(spans[2]["cost_source"], "calculated");
        assert_eq!(spans[0]["status_message"], "");
        assert_eq!(spans[0]["cost_source"], "none");
        // The generation named only the request model, and the fields mapped from its attributes.
        assert_eq!(spans[2]["model"], "");
        assert_eq!(spans[2]["model_requested"], "gpt-4o-mini");
        assert_eq!(spans[2]["provider"], "openai");
        assert_eq!(spans[2]["finish_reasons"], json!(["stop"]));
        assert_eq!(spans[2]["prompt_name"], "support-triage");
        assert_eq!(spans[2]["prompt_version"], "3");
        assert_eq!(spans[2]["version"], "2.1.0");
        assert_eq!(
            spans[2]["completion_start_time"],
            "2026-11-17T09:29:02.120000Z"
        );
        assert_eq!(spans[0]["model_requested"], "");
        assert_eq!(spans[0]["finish_reasons"], json!([]));
        assert_eq!(spans[0]["completion_start_time"], Value::Null);
        // The service that sent each span, and the head's in the summary.
        assert_eq!(spans[0]["service_name"], "go-orders-service");
        assert_eq!(spans[0]["service_version"], "1.4.2");
        assert_eq!(spans[2]["service_name"], "go-orders-service");
        assert_eq!(spans[1]["service_name"], "");
        assert_eq!(spans[1]["service_version"], "");
        let summary = &detail.body["summary"];
        assert_eq!(summary["service_name"], "go-orders-service");
        assert_eq!(summary["service_version"], "1.4.2");
        assert_whole(&detail.body);
        insta::assert_snapshot!("trace_detail", detail.pretty());
        // A trace only the recent index holds has none of it yet.
        let recent = get(&api, &path(1, &format!("/traces/{}", trace(2)))).await;
        assert_eq!(recent.status, StatusCode::OK, "{:#}", recent.body);
        for span in recent.body["spans"].as_array().unwrap() {
            for field in [
                "status_message",
                "cost_source",
                "model_requested",
                "provider",
                "finish_reasons",
                "prompt_name",
                "prompt_version",
                "version",
                "completion_start_time",
                "service_name",
                "service_version",
            ] {
                assert_eq!(span[field], Value::Null, "{field}: {span:#}");
            }
        }
        assert_eq!(recent.body["summary"]["service_name"], "");
        assert_eq!(recent.body["summary"]["service_version"], "");
        // `hint_time` is accepted in place of a window, and changes nothing.
        let hinted = path(1, &format!("/traces/{}?hint_time={}", trace(1), ago(60)));
        assert_eq!(get(&api, &hinted).await.body, detail.body);

        let children = get(
            &api,
            &path(
                1,
                &format!("/traces/{}/spans?parent_span_id=000000000000000a", trace(1)),
            ),
        )
        .await;
        assert_eq!(children.status, StatusCode::OK, "{:#}", children.body);
        assert_eq!(
            ids(&children.body["data"], "span_id"),
            ["000000000000000b", "000000000000000c"]
        );
        assert_eq!(children.body["data"][0]["child_count"], 1);
        assert_eq!(children.body["data"][1]["child_count"], 0);
        assert_eq!(
            children.body["data"][1]["status_message"],
            "disk quota exceeded"
        );
        assert_eq!(children.body["data"][1]["cost_source"], "calculated");
        assert_eq!(children.body["data"][1]["model_requested"], "gpt-4o-mini");
        assert_eq!(
            children.body["data"][1]["service_name"],
            "go-orders-service"
        );
        assert_whole(&children.body);
        insta::assert_snapshot!("span_children", children.pretty());

        let bounds = get(&api, &path(1, "/data-bounds")).await;
        assert_eq!(bounds.status, StatusCode::OK, "{:#}", bounds.body);
        assert_eq!(bounds.body["max_window_days"], 30);
        assert_eq!(bounds.body["retention_horizon"], Value::Null);
        assert_eq!(bounds.body["server_time"], bounds.body["meta"]["as_of"]);
        assert_eq!(bounds.body["mcp"]["client"]["first"], Value::Null);
        assert_whole(&bounds.body);
        insta::assert_snapshot!("data_bounds", bounds.pretty());
    });
}

#[test]
fn pages_follow_next_cursor_and_cursors_stay_with_their_request() {
    run(|env| async move {
        let mut world = World::new(100);
        for n in 1..=5 {
            world.ack(vec![span(n, 10 * n, 0, ago(100 - n as i64))]);
        }
        world.settle();
        let api = api(&env, &world);

        let mut seen = Vec::new();
        let mut cursor = None::<String>;
        loop {
            let extra =
                cursor.map_or_else(|| "&limit=2".to_owned(), |c| format!("&limit=2&cursor={c}"));
            let page = get(&api, &traces_uri(&extra)).await;
            assert_eq!(page.status, StatusCode::OK, "{:#}", page.body);
            seen.extend(ids(&page.body["data"], "trace_id"));
            // Only the first page issues a head cursor.
            assert_eq!(page.body["head_cursor"].is_string(), seen.len() <= 2);
            match page.body["next_cursor"].as_str() {
                Some(next) => {
                    assert_eq!(page.body["has_more"], true);
                    cursor = Some(next.to_owned());
                }
                None => break,
            }
        }
        let expected: Vec<String> = (1..=5).rev().map(|n| trace(n).to_string()).collect();
        assert_eq!(seen, expected);

        // A cursor is bound to its window.
        let first = get(&api, &traces_uri("&limit=2")).await;
        let next = first.body["next_cursor"].as_str().unwrap();
        let other_window = window(
            NOW.saturating_add_micros(-HOUR),
            NOW.saturating_add_micros(HOUR),
        );
        let moved = get(
            &api,
            &format!("{}?{other_window}&cursor={next}", path(1, "/traces")),
        )
        .await;
        moved.assert_problem(400, "cursor_invalid");
        // A head cursor is not a page cursor.
        let head = first.body["head_cursor"].as_str().unwrap();
        get(&api, &traces_uri(&format!("&cursor={head}")))
            .await
            .assert_problem(400, "cursor_invalid");
    });
}

/// Changes the payload character at `at` to another base64url character.
fn changed_at(cursor: &str, at: usize) -> String {
    let mut bytes = cursor.as_bytes().to_vec();
    bytes[at] = if bytes[at] == b'A' { b'B' } else { b'A' };
    String::from_utf8(bytes).unwrap()
}

#[test]
fn tampered_expired_and_foreign_cursors_are_cursor_invalid() {
    run(|env| async move {
        let mut world = World::new(100);
        for n in 1..=3 {
            world.ack(vec![span(n, 10 * n, 0, ago(100 - n as i64))]);
        }
        world.settle();
        let api = api(&env, &world);
        let first = get(&api, &traces_uri("&limit=1")).await;
        let next = first.body["next_cursor"].as_str().unwrap().to_owned();
        let head = first.body["head_cursor"].as_str().unwrap().to_owned();
        let page = |cursor: &str| traces_uri(&format!("&limit=1&cursor={cursor}"));
        let refused = |reply: crate::Reply, reason: &str| {
            reply.assert_problem(400, "cursor_invalid");
            assert_eq!(
                reply.body["detail"],
                format!("{reason}; restart from the first page")
            );
        };
        // As issued, the cursor opens.
        let second = get(&api, &page(&next)).await;
        assert_eq!(second.status, StatusCode::OK, "{:#}", second.body);
        assert_eq!(
            ids(&second.body["data"], "trace_id"),
            [trace(2).to_string()]
        );

        // Any change to the text fails the MAC: here one character of the payload ("v1.test." is 8 long).
        refused(
            get(&api, &page(&changed_at(&next, 20))).await,
            "the cursor's MAC does not verify",
        );
        refused(
            get(
                &api,
                &traces_uri(&format!("&since={}", changed_at(&head, 20))),
            )
            .await,
            "the cursor's MAC does not verify",
        );
        // A key id this node does not hold.
        refused(
            get(&api, &page(&next.replacen("v1.test.", "v1.retired.", 1))).await,
            "the cursor names an unknown signing key",
        );
        // Project 2's key, on project 2's list, with project 1's cursor.
        let foreign = send(
            &api,
            Method::GET,
            &format!("{}?{}&limit=1&cursor={next}", path(2, "/traces"), day()),
            Some(&other_key()),
        )
        .await;
        refused(foreign, "the cursor belongs to another project");
        // A head cursor is not a page cursor, and a page cursor of the trace list is not one of span children.
        refused(
            get(&api, &page(&head)).await,
            "the cursor is of the other kind",
        );
        let children = path(
            1,
            &format!(
                "/traces/{}/spans?parent_span_id=000000000000000a&cursor={next}",
                trace(1)
            ),
        );
        refused(
            get(&api, &children).await,
            "the cursor belongs to another list",
        );

        // Before a store is configured the cursor is still checked first: as issued it passes and the store is
        // what is missing; changed, it is refused.
        let without = api_without_store(&env);
        get(&without, &page(&next))
            .await
            .assert_problem(503, "telemetry_store_unavailable");
        refused(
            get(&without, &page(&changed_at(&next, 20))).await,
            "the cursor's MAC does not verify",
        );

        // A day after it was issued the cursor has expired, page and head cursors alike.
        env.clock.sleep(Duration::from_secs(24 * 3_600)).await;
        refused(get(&api, &page(&next)).await, "the cursor has expired");
        refused(
            get(&api, &traces_uri(&format!("&since={head}"))).await,
            "the cursor has expired",
        );
        // A fresh first page issues fresh cursors.
        let again = get(&api, &traces_uri("&limit=1")).await;
        let next = again.body["next_cursor"].as_str().unwrap();
        assert_eq!(get(&api, &page(next)).await.status, StatusCode::OK);
    });
}

#[test]
fn live_tail_returns_what_arrived_after_the_head_cursor() {
    run(|env| async move {
        let mut world = World::new(100);
        world.ack(vec![span(1, 10, 0, ago(60))]);
        let api = api(&env, &world);
        let first = get(&api, &traces_uri("")).await;
        let head = first.body["head_cursor"].as_str().unwrap().to_owned();

        world.ack(vec![span(2, 20, 0, ago(30))]);
        world.ack(vec![span(3, 30, 0, ago(20))]);
        let tail = get(&api, &traces_uri(&format!("&since={head}"))).await;
        assert_eq!(tail.status, StatusCode::OK, "{:#}", tail.body);
        assert_eq!(
            ids(&tail.body["data"], "trace_id"),
            [trace(3).to_string(), trace(2).to_string()]
        );
        assert_eq!(tail.body["new_count"], 2);
        assert_eq!(tail.body["has_more"], false);
        assert_eq!(tail.body["next_cursor"], Value::Null);
        let next_head = tail.body["head_cursor"].as_str().unwrap();
        assert_ne!(next_head, head);
        insta::assert_snapshot!("live_tail", tail.pretty());

        // Nothing new since the last response.
        let quiet = get(&api, &traces_uri(&format!("&since={next_head}"))).await;
        assert_eq!(quiet.body["new_count"], 0);
        assert_eq!(quiet.body["data"], Value::Array(Vec::new()));
        // `since` and `cursor` do not combine.
        let both = get(&api, &traces_uri(&format!("&since={head}&cursor={head}"))).await;
        both.assert_problem(422, "validation_failed");
        assert_eq!(both.field_errors(), [("/since", "conflict")]);
    });
}

#[test]
fn meta_says_when_the_store_is_down_and_when_stage_b_lags() {
    run(|env| async move {
        let mut world = two_traces();
        let api = api(&env, &world);
        world.store.set_unavailable(true);

        // The index still answers for trace 2, and the response says rows may be missing.
        let list = get(&api, &traces_uri("")).await;
        assert_eq!(list.status, StatusCode::OK, "{:#}", list.body);
        assert_eq!(ids(&list.body["data"], "trace_id"), [trace(2).to_string()]);
        assert_eq!(list.body["meta"]["partial"], true);
        assert_eq!(list.body["meta"]["partial_reason"], "store_unavailable");
        let detail = get(&api, &path(1, &format!("/traces/{}", trace(2)))).await;
        assert_eq!(detail.body["meta"]["partial_reason"], "store_unavailable");
        assert_eq!(detail.body["span_count"], 2);
        let bounds = get(&api, &path(1, "/data-bounds")).await;
        assert_eq!(bounds.body["meta"]["partial"], true);

        // Nothing in the index for trace 1: the store's outage is the answer.
        get(&api, &path(1, &format!("/traces/{}", trace(1))))
            .await
            .assert_problem(503, "telemetry_store_unavailable");

        // Stage B has not applied an acknowledged frame: lists and bounds say they may trail.
        world.store.set_unavailable(false);
        world.ack_only(vec![span(3, 30, 0, ago(10))]);
        let list = get(&api, &traces_uri("")).await;
        assert_eq!(
            list.body["meta"]["consistency"], "lagging",
            "{:#}",
            list.body
        );
        assert_eq!(list.body["meta"]["partial"], false);
        let bounds = get(&api, &path(1, "/data-bounds")).await;
        assert_eq!(bounds.body["meta"]["consistency"], "lagging");
        let children = get(
            &api,
            &path(
                1,
                &format!("/traces/{}/spans?parent_span_id=0000000000000014", trace(2)),
            ),
        )
        .await;
        assert_eq!(
            children.body["meta"]["consistency"], "lagging",
            "{:#}",
            children.body
        );
    });
}

#[test]
fn a_read_stuck_behind_the_read_barrier_ends_with_request_timeout() {
    run(|env| async move {
        let mut world = World::new(100);
        world.ack(vec![span(1, 10, 0, ago(60))]);
        // Acknowledged, and stage B never applies it: trace by id waits on the barrier, whose clock never moves.
        world.ack_only(vec![span(1, 11, 10, ago(59))]);
        let api = api(&env, &world);
        let started = env.clock.now();
        let stuck = get(&api, &path(1, &format!("/traces/{}", trace(1)))).await;
        stuck.assert_problem(408, "request_timeout");
        let waited = env.clock.now().saturating_duration_since(started);
        assert!(
            (Duration::from_secs(30)..Duration::from_secs(31)).contains(&waited),
            "{waited:?}"
        );
    });
}
