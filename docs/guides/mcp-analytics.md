# MCP analytics

The **MCP** pages answer questions about MCP servers from the operations Crucible records: which servers and tools
are called, how often they fail and why, how long they take, who calls them, and what a deploy changed. They read the
MCP operations that the SDK wrappers, `crucible proxy` and spans with the MCP semantic conventions produce
([MCP](mcp.md)). The same answers come from the REST API and from Crucible's MCP server.

## The scope of every page

The bar at the top of every MCP page sets what its sections read, and keeps it in the address:

- **Side.** Server side reads the servers' record of the calls they answered; client side reads the agents' record
  of the calls they made. The two sides are never added together.
- **Capture source.** Automatic reads each server from the best source that has calls in the time range: the SDK,
  then the proxy, then OTLP spans. SDK, Proxy and OTLP read only that source. A server's calls always come from one
  source, never a sum of two, and every section names the source it read for each server.
- **Include caller faults.** Calls the caller caused, such as invalid parameters, are left out of calls, errors and
  latency unless this is on. Every answer counts them apart as caller faults.

The time range is the shell's, at most the project's maximum window (30 days by default).

## Pages

| Page | What it shows |
|---|---|
| Servers | For each server: its version, calls, error rate, caller faults, p50, p90 and p99 latency, how many clients called it, and its last call; a server's name opens **Tools** for that server. The API's rows also carry each server's errors and how many deploys it had in the range |
| Tools | For each tool: the same measures and its response bytes. Tools a server listed that nobody called are under **Unused**, with the hash of their latest listed schema. Listings come from servers on the TypeScript SDK; the Python, Go and Rust SDKs and the proxy send none, so **Unused** lists nothing for their servers |
| Tool | One tool: calls and errors over time as bars, and latency as one range per bucket (a dot for p50, a square for p90, a triangle for p99), with deploy markers and a table view; its error classes and its top clients. A range has at most 200 buckets: minutes for an hour, quarter hours for a day, hours for 7 days and days for 30 days |
| Errors | Calls by error class, and the failing methods and targets; the breakdown groups the errors by message and JSON-RPC code. The subclass that an SDK gives a tool error (auth, rate limit, upstream or business) is in the API's breakdown (`view=breakdown`), in `list_mcp_errors` and in `crucible_sql.mcp_operations.error_subclass`; the page shows the class only |
| Clients | Calls by client name, or by name and version; names and versions are what the clients reported about themselves |
| Users | The users behind the calls |
| Sessions | The MCP sessions. An operation is grouped by the first of these that it has: the session id of a session-based connection, a session handle (`handleParams` or the identify hook), the trace of an instrumented client's call, and the server process. So in the stateless 2026-07-28 revision, the calls behind the proxy, or to an SDK without a session handle, from clients that send no trace context, land in one **Process** session per process |
| Operations | Every operation, newest first, a page at a time: its start, method, target, server, client, duration and status. **Failed calls only** keeps the failures; a filter by target, client, session or user comes from a link on another page. The API also filters by method and by error class |
| Operation | One operation: its captured arguments and result (the first 16 KiB of each), the other side's record of it, and the rounds of a multi-round call |
| Deploys | Each server's deploys: deploy id, version, first and last seen, and a link that compares a deploy with the one before it. Who observed them shows in the page's source note, such as "Read orders-mcp from the SDK.", not in a column; the API gives it per deploy as `capture_source` |
| Compare | Two deploys of one server: the tools added, removed or with a changed schema, and each tool's calls, error rate, p50 and p99 in both. The API also compares a time range against an earlier one. Added, removed and changed tools come from tool listings, which only the TypeScript SDK sends: for other servers the three lists read **None**, which does not mean that nothing changed |

A server is named by `crucible.mcp.server.name`, else its resource's `service.name`. A deploy is the resource's
`crucible.deploy.id`, else the server's version (`crucible.mcp.server.version`, else `service.version`), as seen on
the server side.

A server's calls, errors and latency count every request and notification it handled, `initialize`, `tools/list`
and `notifications/initialized` included; the Tools and Tool pages count `tools/call` only. A tool's response bytes
are the sum of the sizes recorded for its calls: a tool whose calls carry no sizes shows **Not recorded** on the
Tools page, while `request_bytes` and `response_bytes` in the API read 0.

## Percentiles

The p50, p90 and p99 latencies are read from a histogram, so each is an estimate within 3.125% of the true value,
and can exceed the slowest call. Exact values are in the SQL workspace, from each operation's `duration_us`:

```sql
SELECT server_name, target_name, count() AS calls,
       quantileExact(0.99)(duration_us) AS p99_us, max(duration_us) AS max_us
FROM crucible_sql.mcp_operations
WHERE start_time >= {from:DateTime64(6)} AND start_time < {to:DateTime64(6)}
  AND side = 'server' AND method = 'tools/call' AND caller_fault = 0
GROUP BY server_name, target_name
ORDER BY p99_us DESC
```

The pages read each server from one capture source; for a server captured twice, add a `capture_source` condition
(`sdk`, `proxy_stdio`, `proxy_http` or `otlp`).

## Long time ranges

The pages read a per-minute rollup. Over a time range of 12 hours or more, they read the range's whole hours from an
hourly rollup and only the minutes at its edges from the per-minute one, with the same numbers. A longer range still
reads more rows, so over 7 or 30 days with many servers a page can take seconds to answer. A read made with an API
key runs under its class's 5-second limit, and one that passes it answers `query_timeout`: narrow the time range, or
name a server.

## Alerts and dashboards

Alert rules can watch MCP calls: their count, error rate, errors, and p50, p90 or p99 latency, by server or target,
on one side and from one capture source ([alerts](alerts.md)). The MCP servers starter dashboard charts the server
side ([dashboards](dashboards.md)). Its **Calls by tool** and **Errors by tool** split the calls by target, so
methods without a tool, such as the handshake and `tools/list`, show as **(none)**.

## Crucible's MCP server

Five read-only tools give a coding agent the same answers: `list_mcp_servers`, `list_mcp_tools`, `get_mcp_tool`,
`list_mcp_errors` and `compare_mcp_deploys` ([Crucible's MCP server](mcp-server.md)).

## Through the API

The routes under `projects/{project_id}/mcp/` take `side` (`client` or `server`), `from` and `to`, and optionally
`source` (`auto`, `sdk`, `proxy` or `otlp`), `include_caller_faults` and `server`
([API reference](../api/README.md#mcp-analytics)):

```sh
curl -s -H "Authorization: Bearer $CRUCIBLE_SECRET_KEY" \
  "$CRUCIBLE_URL/api/v1/projects/$PROJECT_ID/mcp/servers?side=server&from=2026-11-20T00:00:00Z&to=2026-11-21T00:00:00Z"
```

```json
{
  "data": [
    {
      "server_name": "weather-server",
      "stats": {
        "calls": 33, "errors": 3, "error_rate": 0.0909, "caller_faults": 2,
        "latency": {"p50_us": 39936, "p90_us": 88064, "p99_us": 88064},
        "last_seen": "2026-11-20T03:53:31.100900Z"
      },
      "clients": 2, "version": "1.3.0", "deploys": 2
    }
  ],
  "capture_sources": [{"server_name": "weather-server", "available": ["sdk"], "chosen": "sdk"}],
  "saturated": false,
  "meta": {"as_of": "2026-11-20T03:58:36.434682Z", "partial": false, "consistency": "strong"}
}
```

The answer above is cut to one server. Its two caller faults (calls refused with JSON-RPC `-32602`, invalid
parameters) are counted apart; with `include_caller_faults=true` the same server answers 35 calls and 5 errors. A
request without `side` answers 422 with `/side` `required`.
