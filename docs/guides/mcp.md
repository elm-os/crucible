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

Crucible needs ClickHouse 26.3 or newer, with an admin user that may manage access, and Postgres. To run it against
the ones you have, put this `.env` beside `compose.cloud.yaml`
([your own ClickHouse and Postgres](../self-hosting/README.md#your-own-clickhouse-and-postgres) has the details):

```sh
CRUCIBLE_CLICKHOUSE_URL=http://<clickhouse host>:8123
CRUCIBLE_CLICKHOUSE_USER=crucible_admin
CRUCIBLE_CLICKHOUSE_PASSWORD=<that user's password>
CRUCIBLE_POSTGRES_URL=postgres://crucible:<password>@<postgres host>:5432/crucible
CRUCIBLE_MASTER_KEY=<openssl rand -hex 32>
CRUCIBLE_IMAGE=ghcr.io/elm-os/crucible:0.1.4
```

Then fetch the Compose file, start it, and print the one-time setup link that the server logs while it has no owner:

```sh
curl -fsSLO https://raw.githubusercontent.com/elm-os/crucible/v0.1.4/deploy/compose/compose.cloud.yaml
docker compose -f compose.cloud.yaml up -d --wait
docker compose -f compose.cloud.yaml logs crucible | grep 'setup/?token='
```

Open `http://<crucible host>:8080/setup/?token=<token>` and give the organization's name, your name, your email and a
password. The page signs you in as the owner
([quickstart step 3](../self-hosting/quickstart.md#3-create-the-organization-and-its-owner)). Without a ClickHouse of
your own, the [quickstart](../self-hosting/quickstart.md) runs Crucible with a bundled one.

### 2. Make a key with Ingest

In **Settings**, **API keys**, choose **New project** and give it a name: one project per environment
([notes](#notes-for-mcp-servers)). Then choose **Create key**, uncheck **Read** and **Write** so that only **Ingest**
stays checked, and copy the secret key, `csk_...`, which is shown once
([quickstart step 4](../self-hosting/quickstart.md#4-make-an-api-key)).

### 3. Add an SDK wrapper or the proxy

An SDK wrapper records the most: besides what the proxy sees, error subclasses, the caller's identity on stdio
too, and the calls the server makes to other systems. The proxy needs no code change. Both send to the Crucible
server's OTLP listener with the key, which the lines below read from two variables in the environment of the
server's process:

```sh
CRUCIBLE_ENDPOINT=http://<crucible host>:4318
CRUCIBLE_SECRET_KEY=csk_...
```

A stdio server gets only the environment that its MCP client gives it: put the two variables in the `env` of the
server's entry in the client's configuration, as [MCP proxy](mcp-proxy.md#stdio-servers) shows.

For an SDK, install the one of the server's language and add these lines.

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
crucible proxy stdio -- node server.js                                        # a stdio server
crucible proxy http --listen 127.0.0.1:8090 --upstream http://127.0.0.1:3000  # HTTP: clients use :8090/mcp
```

[MCP proxy](mcp-proxy.md) has the configuration of an MCP client that starts the proxy.

### 4. Make one tool call

From an MCP client that uses the server, call one of its tools.

### 5. Open MCP, Servers

Open `http://<crucible host>:8080/mcp/servers/`, or choose **MCP** in the navigation. The MCP pages are at
`/mcp/servers/`, `/mcp/tools/` and so on: `/mcp/` itself is Crucible's own MCP server, which answers a browser with a
JSON 404. Keep **Server side**, choose **1h** in the time range, and the server is listed. Its **Calls** count every
message the server handled, the handshake (`initialize`, or `server/discover` in the 2026-07-28 revision) and
`tools/list` included, so one tool call from a new client counts several there and one on **Tools**.

| Page | What it shows |
|---|---|
| **Servers** | Each server: its version, calls, error rate, caller faults, p50, p90 and p99 latency, how many clients called it, and its last call. A server's name opens **Tools** for that server |
| **Tools** | **Called**: each tool with the same measures and its response bytes. **Unused**: the tools a server listed that had no call, with their schema hash; only the TypeScript SDK sends tool listings |
| A tool | Opens from its name on **Tools**: its calls and errors over time with deploy markers, latency percentiles, error classes and top clients, and a link to its recent operations |
| **Errors** | How many calls failed, by error class, with the failing methods and targets. **By message** groups the failures by message and JSON-RPC code |
| **Clients** | Calls and latency by client name, and **By version** by name and version, as the clients report them |
| **Users** | The users behind the calls: how each was identified, and their calls, errors and sessions. Empty until the server sends a user id or a token subject |
| **Sessions** | Each session: what it is grouped by, its client, calls and errors |
| **Operations** | Every operation, newest first; **Failed calls only** keeps the failures. A row opens the operation: its fields, captured arguments and result, the other side's record of it, and **Open in the trace** |
| **Deploys** | Each server's deploys: version, first and last seen, and a link that compares a deploy with the one before it |
| **Compare** | Two deploys of one server: the tools added, removed or with a changed schema, from tool listings, which only the TypeScript SDK sends; and each tool's calls, error rate, p50 and p99 in both |

Each MCP message is also a span. One that came without the client's trace context is a one-span trace on **Home** and
**Traces**, with **Cost** and **Tokens** at 0. **Home** counts caller faults as errors and the MCP pages do not, so
the same calls can read a higher error rate there. MCP sessions are on **MCP**, **Sessions**, not on the top-level
**Sessions** page.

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
| Tool listings | Each `tools/list` answer: tool names and full schemas | Each tool's name and a hash of its schema | None: listings are kept whatever the settings, and reads leave out those last seen before **Keep data for** | Only TypeScript sends them |
| Resource URI of a `resources/*` request | From TypeScript: the raw URI, unscrubbed | As sent, as the operation's target | **Keep data for** | Python, Go, Rust and the proxy do not send it |
| Arguments and results | Opt-in per tool, by a capture rule: sampled, scrubbed, cut at 16 KiB per field by default | Beside the operation, as the tool span's input and output, and the first 1,024 bytes of each as the span's preview | **Keep MCP arguments and results for**, **Keep inputs and outputs for**, and **Keep data for** (the preview) | A rule records both by default in TypeScript, Python and the proxy, and only what it sets in Go and Rust. TypeScript records the whole result but its `requestState`; the others its content, structured content and `isError`. Python also replaces the values under `Authorization`, `Proxy-Authorization`, `Cookie`, `Set-Cookie` and `requestState` keys; Go and Rust run their custom scrub hook |
| State of a multi-round request | Only as a keyed hash (HMAC-SHA256 with the sender's secret key, 16 bytes) | The hash | **Keep data for** | |
| `Authorization` and cookie values, raw IP addresses, raw session ids, `requestState` values, baggage, `Mcp-Param-*` values | Never | | | |

Captured content is kept in three places, each under its own setting: beside the operation, under **Keep MCP arguments
and results for**; as the tool span's input and output, under **Keep inputs and outputs for**; and its first 1,024 bytes
as the span's input and output previews, under **Keep data for**. To bound captured content, set the first two; the
previews go only with the data. Tool listings and deploys are kept whatever the settings, and reads leave out those last
seen before **Keep data for**.

Crucible does not scrub on the server; only the SDKs and the proxy scrub. Spans from other OpenTelemetry
instrumentation, and the input and output of spans that a server makes with an SDK's `observe`, are stored as sent. The
shared rules of `conformance/scrub-rules.json` match values, not key names: PEM blocks, JWTs, bearer tokens, Crucible
secret keys, card numbers that pass the Luhn check, email addresses, IP addresses and phone numbers. Keys of other
services, such as `sk_live_...` keys, match none of them. In TypeScript a cut never keeps part of a token that it
splits, so a long unbroken token across the cap, such as a minified or base64 literal, is dropped whole, and the field
can end far below the cap.

The Python SDK writes the identity keys, the raw token subject included, and the handle id onto the span that the `mcp`
library opens with the global tracer provider, so every other exporter on that provider receives them; exception events
that the application records on that span reach those exporters unscrubbed. `identity="none"` keeps the identity keys
and the handle off the span. Every other span of that provider goes to Crucible too.

## Servers with a search tool and an execute tool

Some servers give an agent two tools, `search` and `execute`, and both take code that the agent writes: `search` finds
what the server's API offers, and `execute` runs code that calls it. The **MCP** pages read such a server per tool:
**Tools** has each tool's calls, error rate, caller faults and p50, p90 and p99 latency, and a tool's page adds its
calls and errors over time, error classes and top clients. **Sessions** and **Clients** count all of a server's calls
together, not per tool.

What `execute` does inside a call takes an SDK wrapper; the proxy sees each call from outside only. With the TypeScript
SDK, wrap each API call that the agent's code makes in `observe`, and classify the failures with `annotateError`:

```ts
import { observe } from "@elm-os/crucible";
import { annotateError } from "@elm-os/crucible/mcp";

class ApiError extends Error {
  operation: string;
  status: number;
  constructor(operation: string, status: number, message: string) {
    super(message);
    this.operation = operation;
    this.status = status;
  }
}

// Each API call that the agent's code makes: a child span of the `tools/call execute` span.
function apiCall(operation: string, method: string, path: string, args: Record<string, unknown>) {
  return observe(operation, { type: "span", input: args }, async (obs) => {
    obs.span.setAttribute("http.request.method", method);
    obs.span.setAttribute("url.template", path);
    const response = await callTheApi(method, path, args); // your API client
    obs.span.setAttribute("http.response.status_code", response.status);
    if (response.status >= 400) {
      throw new ApiError(operation, response.status, `${method} ${path} answered ${response.status}`);
    }
    return response.body;
  });
}

// In the execute handler, around the run of the agent's code:
try {
  const result = await runTheCode(code, apiCall);
  return { content: [{ type: "text", text: JSON.stringify(result) }] };
} catch (error) {
  if (error instanceof ApiError) {
    if (error.status === 429) annotateError("rate_limit");
    else if (error.status === 401 || error.status === 403) annotateError("auth");
    else if (error.status >= 500) annotateError("upstream");
    else annotateError("business");
    return { content: [{ type: "text", text: `${error.operation} failed: ${error.message}` }], isError: true };
  }
  return { content: [{ type: "text", text: `your code threw: ${(error as Error).message}` }], isError: true };
}
```

- **Child spans.** Each `observe` span is a child of the `tools/call execute` span: the trace page shows it under that
  span, and the **Spans** list has a row for it, with the attributes set on `obs.span`. That holds where `observe` runs
  in the handler's own async flow; a span made outside it, such as in a thread or a process that the server starts for
  the code, starts a trace of its own. The other SDKs' helpers are `crucible_sdk.observe` in Python, `crucible.Observe`
  with the handler's `ctx` in Go, and `observe` with the handler's `Context` in Rust.
- **Stored as sent.** The input and output of `observe` spans are not scrubbed: keep secrets out of `input`. The
  TypeScript, Go and Rust SDKs keep a tracer provider of their own, so spans that the application makes with its own
  OpenTelemetry tracer need an exporter of their own to reach Crucible.
- **Failures by kind.** The handler gives each failed API call a subclass: `rate_limit` for 429, `auth` for 401 and 403,
  `upstream` for a 5xx answer, and `business` for any other. An error in the agent's own code gets none and stays a tool
  error of class `tool_execution`. A subclass refines a tool error only, a result with `isError: true` as the handler
  returns; a JSON-RPC error takes none. The other SDKs have `annotate_error` in Python and Rust and
  `cruciblemcp.AnnotateError` in Go. The subclass is kept as `error_subclass`, which the API's error breakdown
  (`view=breakdown`), `list_mcp_errors` with `breakdown: true` and `crucible_sql.mcp_operations` show; the MCP pages
  show the error class.
- **The code, by an opt-in rule.** A capture rule names a tool and records all of its arguments, so a rule for `execute`
  records the code that the agent sent, scrubbed and cut at 16 KiB per field by default. The scrub rules match values,
  not names, and keys of other services match none of them, so a secret written into the code is kept unless a rule
  matches it; in TypeScript a long unbroken literal across the cap is dropped whole. In TypeScript, Python and the proxy
  a rule records the result too unless `result` is false; in Go and Rust it records only what it sets. The captured code
  is kept as the table [above](#what-leaves-your-server-and-what-crucible-keeps) says.

| Sender | A rule that records the code of `execute` and not its result |
|---|---|
| TypeScript | `instrument(server, { capture: [{ tool: "execute", result: false }] })` |
| Python | `crucible_sdk.mcp.instrument(server, capture=[crucible_sdk.mcp.Capture(tool="execute", result=False)])` |
| Go | `cruciblemcp.Options{Capture: []cruciblemcp.CaptureRule{{Tool: "execute", Args: true}}}` |
| Rust | `crucible_sdk::mcp::Options { capture: vec![CaptureRule { tool: "execute".into(), args: true, ..CaptureRule::default() }], ..Default::default() }` |
| Proxy | `--capture 'execute,result=false'` |

The MCP pages do not break `execute` down by API operation, and the **Spans** list cannot be sorted by duration. The
[SQL workspace](sql-workspace.md) answers both from the child spans. In these queries, put the server's service name in
`service_name`; `parent_span_id != '0000000000000000'` leaves out root spans. The slowest API spans:

```sql
SELECT name, trace_id, span_id, duration_us, status_code
FROM crucible_sql.spans
WHERE start_time >= {from:DateTime64(6)} AND start_time < {to:DateTime64(6)}
  AND service_name = 'orders-mcp' AND observation_type = 'span'
ORDER BY duration_us DESC
LIMIT 5
```

Calls, errors and latency per API operation:

```sql
SELECT name AS operation, count() AS calls, countIf(status_code = 'error') AS errors,
       quantile(0.5)(duration_us) AS p50_us, quantile(0.9)(duration_us) AS p90_us
FROM crucible_sql.spans
WHERE start_time >= {from:DateTime64(6)} AND start_time < {to:DateTime64(6)}
  AND service_name = 'orders-mcp' AND observation_type = 'span' AND parent_span_id != '0000000000000000'
GROUP BY operation
ORDER BY calls DESC
```

The HTTP status of each API operation, from the attributes of its spans:

```sql
SELECT s.name AS operation, JSONExtractInt(p.attributes, 'http.response.status_code') AS http_status, count() AS calls
FROM crucible_sql.spans AS s
INNER JOIN crucible_sql.span_payloads AS p ON p.trace_id = s.trace_id AND p.span_id = s.span_id
WHERE s.start_time >= {from:DateTime64(6)} AND s.start_time < {to:DateTime64(6)}
  AND p.start_time >= {from:DateTime64(6)} AND p.start_time < {to:DateTime64(6)}
  AND s.service_name = 'orders-mcp' AND s.observation_type = 'span' AND s.parent_span_id != '0000000000000000'
GROUP BY operation, http_status
ORDER BY operation, http_status
```

Failed tool calls by subclass:

```sql
SELECT target_name, error_subclass, count() AS calls
FROM crucible_sql.mcp_operations
WHERE start_time >= {from:DateTime64(6)} AND start_time < {to:DateTime64(6)}
  AND side = 'server' AND method = 'tools/call' AND status != 'ok' AND capture_source = 'sdk'
GROUP BY target_name, error_subclass
ORDER BY calls DESC
```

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
