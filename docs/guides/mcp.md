# MCP

Crucible covers MCP from both ends. An MCP server reports every operation it handles, through an SDK wrapper or
`crucible proxy`; an agent's MCP client calls carry their trace context to the server, so the agent's trace holds
the server's side too; and Crucible's own MCP server lets a coding agent read its traces.

| Want to | Use |
|---|---|
| Record what an MCP server does, with error subclasses, user identity and opt-in arguments and results | The SDK wrapper of the server's language, below |
| Record what an MCP server does without changing it, in any language, with opt-in arguments and results | [`crucible proxy`](mcp-proxy.md) |
| See an agent's MCP calls and the servers' handling of them in one trace | The SDK's client wrapper in the agent, and a wrapper or the proxy on the server |
| Let a coding agent list, read and search traces | [Crucible's MCP server](mcp-server.md) at `/mcp` |

## MCP server analytics in five steps

These steps take an MCP server from no Crucible to its calls on the **MCP** pages.

### 1. Run Crucible

The [quickstart](../self-hosting/quickstart.md) runs Crucible with Docker Compose and a bundled ClickHouse and
Postgres. To use a ClickHouse you already run, 26.3 or newer with an admin user that may manage access, run
`compose.cloud.yaml` against it and a Postgres instead
([your own ClickHouse and Postgres](../self-hosting/README.md#your-own-clickhouse-and-postgres)). Either way, create
the owner as in [quickstart step 3](../self-hosting/quickstart.md#3-create-the-organization-and-its-owner) and open
the UI on port 8080.

### 2. Make a key with Ingest

In **Settings**, **API keys**, choose **Create key**, leave only **Ingest** checked, and copy the secret key,
`csk_...`, which is shown once ([quickstart step 4](../self-hosting/quickstart.md#4-make-an-api-key)). A key belongs
to one project: use one project per environment ([notes](#notes-for-mcp-servers)).

### 3. Add an SDK wrapper or the proxy

An SDK wrapper records the most: besides what the proxy sees, error subclasses, the caller's identity on stdio
too, and the calls the server makes to other systems. The proxy needs no code change. Both send to the Crucible
server's OTLP listener, `http://<crucible host>:4318`, with the key.

For an SDK, install the one of the server's language and add these lines. TypeScript and Python read
`CRUCIBLE_ENDPOINT` and `CRUCIBLE_SECRET_KEY` from the environment.

TypeScript, with the 2.x line of the official MCP SDK ([guide](sdk-typescript.md#instrument-an-mcp-server)):

```ts
import { init, shutdown } from "@elm-os/crucible";
import { instrument } from "@elm-os/crucible/mcp";

init({ serviceName: "orders-mcp" });
process.stdin.on("end", () => void shutdown()); // on stdio, export what is queued when the client goes away
await instrument(server).connect(new StdioServerTransport());
```

Python, with `mcp` 2.3 or newer ([guide](sdk-python.md#instrument-an-mcp-server)):

```python
import crucible_sdk
import crucible_sdk.mcp

crucible_sdk.init(service_name="orders-mcp")
crucible_sdk.mcp.instrument(server)  # before server.run(...)
```

Go, with the official MCP Go SDK ([guide](sdk-go.md#instrument-an-mcp-server)). Check each `err`, and call
`crucible.Shutdown` before the process exits, as the guide's example does:

```go
err := crucible.Init(crucible.Options{ServiceName: "orders-mcp",
	Endpoint: os.Getenv("CRUCIBLE_ENDPOINT"), SecretKey: os.Getenv("CRUCIBLE_SECRET_KEY")})
in, err := cruciblemcp.Instrument(server, cruciblemcp.Options{})
err = server.Run(ctx, in.Transport(&mcp.StdioTransport{}))
```

Rust, with rmcp 3.11 ([guide](../../sdk/rust/README.md#instrument-an-mcp-server)). Call
`crucible_sdk::shutdown().await` before the process exits:

```rust
crucible_sdk::init(crucible_sdk::Options { endpoint: std::env::var("CRUCIBLE_ENDPOINT")?,
    secret_key: std::env::var("CRUCIBLE_SECRET_KEY")?, ..Default::default() })?;
let instrumentation = crucible_sdk::mcp::Instrumentation::new(crucible_sdk::mcp::Options::default())?;
let running = instrumentation.wrap(handler).serve(rmcp::transport::stdio()).await?;
```

For the proxy, install the `crucible` binary on the server's host
([the binary](../self-hosting/README.md#the-binary)) and put it in front of the server:

```sh
export CRUCIBLE_ENDPOINT=http://<crucible host>:4318 CRUCIBLE_SECRET_KEY=csk_...
crucible proxy stdio -- node server.js                                        # a stdio server
crucible proxy http --listen 127.0.0.1:8090 --upstream http://127.0.0.1:3000  # HTTP: clients use :8090/mcp
```

[MCP proxy](mcp-proxy.md) has the configuration of an MCP client that starts the proxy.

### 4. Make one tool call

From an MCP client that uses the server, call one of its tools.

### 5. Open MCP, Servers

**MCP** in the navigation opens **Servers**. Keep **Server side**, choose **1h** in the time range, and the server is
listed. Its **Calls** count every message it handled, `initialize`, `notifications/initialized` and `tools/list`
included, so one tool call from a new client counts several there and one on **Tools**.

| Page | What it shows |
|---|---|
| **Servers** | Each server: its version, calls, error rate, caller faults, p50, p90 and p99 latency, how many clients called it, and its last call. A server's name opens **Tools** for that server |
| **Tools** | **Called**: each tool with the same measures and its response bytes. **Unused**: the tools a server listed that had no call, with their schema hash |
| A tool | Opens from its name on **Tools**: its calls and errors over time with deploy markers, latency percentiles, error classes and top clients, and a link to its recent operations |
| **Errors** | How many calls failed, by error class, with the failing methods and targets. **By message** groups the failures by message and JSON-RPC code |
| **Clients** | Calls and latency by client name, and **By version** by name and version, as the clients report them |
| **Users** | The users behind the calls: how each was identified, and their calls, errors and sessions. Empty until the server sends a user id or a token subject |
| **Sessions** | Each session: what it is grouped by, its client, calls and errors |
| **Operations** | Every operation, newest first; **Failed calls only** keeps the failures. A row opens the operation: its fields, captured arguments and result, the other side's record of it, and **Open in the trace** |
| **Deploys** | Each server's deploys: version, first and last seen, and a link that compares a deploy with the one before it |
| **Compare** | Two deploys of one server: the tools added, removed or with a changed schema, and each tool's calls, error rate, p50 and p99 in both |

An MCP operation is also a span. **Home** and **Traces** list each operation that came without the client's trace
context as a trace of its own, with no cost or tokens. MCP sessions are on **MCP**, **Sessions**, not on the
top-level **Sessions** page.

## SDK wrappers

Each SDK has a server wrapper, which records one span per MCP operation the server handles, in both protocol eras
(the session-based revisions and the stateless 2026-07-28 revision), and a client wrapper, which records each call
an agent makes and puts its trace context in the request's `params._meta`.

| Language | Server | Client | Guide |
|---|---|---|---|
| TypeScript (2.x line of the official MCP SDK) | `instrument(server)` and, for HTTP handlers, `instrumentHandler`, from `@elm-os/crucible/mcp` | `instrumentClient(client)` from `@elm-os/crucible/mcp-client` | [TypeScript SDK](sdk-typescript.md#instrument-an-mcp-server) |
| Python (`mcp` 2.3 or newer) | `crucible_sdk.mcp.instrument(server)` | `crucible_sdk.mcp.instrument_client(client)` | [Python SDK](sdk-python.md#instrument-an-mcp-server) |
| Go (the official MCP Go SDK) | `cruciblemcp.Instrument(server, options)` | `cruciblemcp.InstrumentClient(client, options)` | [Go SDK](sdk-go.md#instrument-an-mcp-server) |
| Rust (rmcp) | `CrucibleService`, feature `mcp` | `TracedClient`, feature `mcp-client` | [Rust SDK](../../sdk/rust/README.md#instrument-an-mcp-server) |

In a tool handler, every wrapper lets the server say more than the wire shows: an error's subclass (auth, rate
limit, upstream, business), whether a failure was the caller's (validation, not found), and who the caller is.
Arguments and results are captured only when you ask for them, per server or per tool, cut at 16 KiB by default and
scrubbed in the SDK with the shared rules of `conformance/scrub-rules.json`. The proxy captures with the same rules
([content capture](mcp-proxy.md#content-capture-opt-in)).

## What Crucible records

Every span that carries `mcp.method.name`, from an SDK, the proxy or any OpenTelemetry instrumentation that follows
the MCP semantic conventions, is stored as a span and recorded as an MCP operation on the client or the server side:
its method, tool, prompt or resource, JSON-RPC id, outcome and error class, duration, protocol era and version,
transport, client name and version, session, the hashed user subject, and the sizes of the request and response.
Captured arguments and results are kept beside it and as the tool span's input and output, under the retention
settings of [what Crucible keeps](#what-leaves-your-server-and-what-crucible-keeps).

**MCP** in the navigation reads them per side: servers, tools (with the ones a server listed but nobody called),
one tool over time with its deploys marked, errors, clients, users, sessions, operations with their captured content,
deploys, and a compare of two deploys (of two windows too, through the API). Each page reads every server from one
capture source, the automatic choice by default, and says which. The same reads are the routes under
`projects/{project_id}/mcp/` (see the [API reference](../api/README.md#mcp-analytics)) and the analytics tools of
[Crucible's MCP server](mcp-server.md); [alert rules](alerts.md) and the MCP servers
[starter dashboard](dashboards.md) read the `mcp_ops` metrics.
[MCP analytics](mcp-analytics.md) describes each page and how it chooses what to read.

The SQL workspace reads them in `crucible_sql.mcp_operations`, `crucible_sql.mcp_contents`,
`crucible_sql.mcp_tool_metrics` (per minute and tool), `crucible_sql.mcp_tools` (the tools, prompts and resources
each server listed) and `crucible_sql.mcp_deploys`:

```sql
SELECT server_name, target_name, status, error_class, count() AS calls, quantile(0.99)(duration_us) AS p99_us
FROM crucible_sql.mcp_operations
WHERE start_time >= {from:DateTime64(6)} AND start_time < {to:DateTime64(6)}
  AND side = 'server' AND method = 'tools/call'
GROUP BY server_name, target_name, status, error_class
ORDER BY calls DESC
```

A call recorded by both an SDK wrapper and the proxy in front of the same server has one row per capture source;
`capture_source` (`sdk`, `proxy_stdio`, `proxy_http` or `otlp`) keeps them apart.

## What leaves your server and what Crucible keeps

Every SDK wrapper and the proxy send the fields marked "always" with each operation; identity and content leave
only as the table says. **Removed by** names the project's
[retention setting](../self-hosting/retention-and-deletion.md#retention) that removes a field.

| Field | Leaves your server | Crucible keeps | Removed by | Where senders differ |
|---|---|---|---|---|
| Method, tool name, JSON-RPC id, outcome, error class, JSON-RPC code, duration, protocol era and version, transport, result type, content block counts | Always | As sent, on the MCP operation | **Keep data for** | Go sends the JSON-RPC id only through `Transport` or `Handler` of its `Instrumentation`. An error subclass comes only from an SDK, when a handler gives one |
| Server name, version and deploy id | Always; the deploy id when one is set | As sent | **Keep data for** | |
| Client name and version, as the client reports them | Always | As sent | **Keep data for** | Python also sends a hash of the client's capabilities |
| Request and response sizes | The request size on HTTP; both sizes from the proxy | As sent | **Keep data for** | The SDKs take the request size from `Content-Length`; the proxy measures both messages, on stdio too |
| User agent | On HTTP | As sent, at most 512 bytes | **Keep data for** | Python's `identity="none"` stops it; no other option does |
| Client address | Only its /24 (IPv4) or /48 (IPv6) prefix | The prefix | **Keep data for** | Python sends it on HTTP, except with `identity="none"`, and `crucible proxy http` always, whatever `--identity` says. TypeScript, Go and Rust never send it |
| Session id | Only as the first 16 bytes of its SHA-256 | The hash | **Keep data for** | |
| Error message of a failed operation | Always, scrubbed and cut at 2,048 bytes | As sent, on the operation and as the span's status message | **Keep data for** | Python also sends the exception event of the `mcp` library, with its stack trace, scrubbed and cut at 16,384 characters (**Keep inputs and outputs for**). The custom scrub hook of Go and Rust runs on the message |
| OAuth client id of a token | By default for a token the hosting server verified | Raw | **Keep data for** | TypeScript, Python and Go send it; Rust never; the proxy only with `--identity claims` or `verified` |
| Issuer and subject of a token | By default for a token the hosting server verified, in Python and Go | The issuer raw; the subject only as a keyed hash (HMAC-SHA256 with a per-project salt, 16 bytes), the raw subject discarded | **Keep data for** | TypeScript and Rust send them only from the identify hook or call; the proxy only with `--identity claims` or `verified` |
| User id and tenant | Opt-in: the identify hook or call | Raw, and the user id on the span too | **Keep data for** | The proxy sends no user id, and a tenant claim only with `--identity` |
| Handle id | Opt-in: `handleParams` or the identify hook; scrubbed, at most 256 bytes | As sent | **Keep data for** | Go's `NoIdentity` and Rust's `no_identity` still send a handle id from `HandleParams` or `handle_params`. Python and Go cut a handle id from the identify hook without scrubbing it |
| Tool listings | Each `tools/list` answer: tool names and full schemas | Each tool's name and a hash of its schema | Hidden by **Keep data for**, counted from its last listing | Only TypeScript sends them |
| Resource URI of a `resources/*` request | From TypeScript: the raw URI, unscrubbed | As sent, as the operation's target | **Keep data for** | Python, Go, Rust and the proxy do not send it |
| Arguments and results | Opt-in per tool, by a capture rule: sampled, scrubbed, cut at 16 KiB per field by default | Beside the operation, as the tool span's input and output, and the first 1,024 bytes of each as the span's preview | **Keep MCP arguments and results for**, **Keep inputs and outputs for**, and **Keep data for** (the preview) | A rule records both by default in TypeScript, Python and the proxy, and only what it sets in Go and Rust. TypeScript records the whole result but its `requestState`; the others its content, structured content and `isError`. Python also replaces the values under `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie` and `requestState` keys; Go and Rust run their custom scrub hook |
| State of a multi-round request | Only as a keyed hash (HMAC-SHA256 with the sender's secret key, 16 bytes) | The hash | **Keep data for** | |
| `Authorization` and cookie values, raw IP addresses, raw session ids, `requestState` values, baggage, `Mcp-Param-*` values | Never | | | |

Captured arguments and results are also the tool span's input and output, which **Keep inputs and outputs for**
covers, so both that setting and **Keep MCP arguments and results for** apply to them. The first 1,024 bytes of each
are also kept as the span's preview, which goes only with **Keep data for**.

Crucible does not scrub on the server; only the SDKs and the proxy scrub. Spans from other OpenTelemetry
instrumentation, and the spans a server makes with an SDK's span helper (`observe`), are stored as sent. The shared
rules of `conformance/scrub-rules.json` match values, not key names: PEM blocks, JWTs, bearer tokens, Crucible secret
keys, card numbers that pass the Luhn check, email addresses, IP addresses and phone numbers.

The Python SDK writes Crucible's keys onto the span that the `mcp` library opens with the global tracer provider, so any
other exporter on that provider receives them: the raw token subject and issuer, the user id and tenant, and the
captured content, scrubbed. It also receives the span's error message and exception events unscrubbed, because the SDK
scrubs those as it exports to Crucible. Every other span of that provider goes to Crucible too.

## Servers with a search tool and an execute tool

Some servers give an agent two tools, `search` and `execute`, and both take code that the agent writes: `search`
finds what the server's API offers, and `execute` runs code that calls it. The **MCP** pages read such a server per
tool: **Tools** has each tool's calls, error rate, caller faults and p50, p90 and p99 latency, and a tool's page adds
its calls and errors over time, error classes and top clients. **Sessions** and **Clients** count all of a server's
calls together, not per tool.

What `execute` does inside a call takes an SDK wrapper; the proxy sees each call from outside only.

- **Each API call as a child span.** In the `execute` handler, wrap each call that the code makes to the API in the
  SDK's span helper. The handler runs under the operation's span, so each call shows under the `tools/call execute` span
  on the trace page, and as a row of its own in the **Spans** list. That holds where the helper runs in the handler's
  own context: in the same async flow in TypeScript and Python, with the handler's `ctx` in Go, and in Rust in the
  handler's task, or in a task given the handler's `Context`. A span made outside it, such as in a thread or process
  that the server starts for the code, starts a trace of its own. These spans are sent as given, without scrubbing:
  record the method, path and status of a call, not its body or credentials.
- **Failures by kind.** When `execute` fails, answer with a tool error (`isError: true`) and give it a subclass:
  `rate_limit`, `auth`, `upstream` or `business` (`annotateError` in TypeScript, `annotate_error` in Python and Rust,
  `cruciblemcp.AnnotateError` in Go). A TypeScript handler that throws, a tool of a Python `MCPServer` that raises
  anything but `MCPError`, and a Go `mcp.AddTool` handler that returns an error answer with a tool error too. A Rust
  handler returns `Ok(CallToolResult::error(...))`, because an `Err` is a JSON-RPC error, of class `internal`. A
  subclass given for a result without `isError` is not recorded. The subclass is kept as `error_subclass`, in the SQL
  workspace's `crucible_sql.mcp_operations` and in the error breakdowns of the API and of `list_mcp_errors`; the MCP
  pages show the error class.
- **The code, by an opt-in rule.** A capture rule names a tool and records all of its arguments, so a rule for
  `execute` records the code the agent sent, cut at 16 KiB per field by default and scrubbed before it leaves the
  server. The scrub rules match values such as tokens, keys and email addresses, not names, so a secret written into
  the code is kept unless its value matches a rule. In TypeScript, Python and the proxy a rule records the result too
  unless `result` is false; in Go and Rust it records only what it sets. The captured code is kept as the table
  [above](#what-leaves-your-server-and-what-crucible-keeps) says.

| Sender | A child span around one API call |
|---|---|
| TypeScript | `const orders = await observe("GET /orders", { type: "span" }, () => api.get("/orders"));` |
| Python | `with crucible_sdk.observe("GET /orders"): orders = api.get("/orders")` |
| Go | `callCtx, step := crucible.Observe(ctx, "GET /orders", crucible.Span)`, then the call with `callCtx`, then `step.End()` |
| Rust | `let step = observe(&Context::current(), "GET /orders", ObservationType::Span);`, then the call, then `step.end();` |

| Sender | A rule that records the code of `execute` and not its result |
|---|---|
| TypeScript | `instrument(server, { capture: [{ tool: "execute", result: false }] })` |
| Python | `crucible_sdk.mcp.instrument(server, capture=[crucible_sdk.mcp.Capture(tool="execute", result=False)])` |
| Go | `cruciblemcp.Options{Capture: []cruciblemcp.CaptureRule{{Tool: "execute", Args: true}}}` |
| Rust | `crucible_sdk::mcp::Options { capture: vec![CaptureRule { tool: "execute".into(), args: true, ..CaptureRule::default() }], ..Default::default() }` |
| Proxy | `--capture 'execute,result=false'` |

## Notes for MCP servers

- **One project per environment.** An MCP operation carries no environment, and the pages count calls by server
  name, so a staging and a production server sent to one project add up as one server. Give each environment a
  project and a key of its own.
- **Start at 24 hours.** Read the MCP pages at **24h** first. Over 7 or 30 days with many servers a page can take
  seconds ([long time ranges](mcp-analytics.md#long-time-ranges)). For 30 days, filter to one server first: choose
  its name on **Servers**, and every MCP page reads only that server until you clear the **Server** chip in the bar
  or open **MCP** from the navigation again.
- **Tool listings.** **Unused** on **Tools**, and **Added**, **Removed** and **Schema changed** on **Compare**, come
  from the tool listings that a server sends, and only the TypeScript SDK sends them. For a server on the proxy or
  on the Python, Go or Rust SDK they stay empty, which does not mean that nothing changed.
