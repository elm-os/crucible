# Changelog

Notable changes to Crucible, newest first. Versions follow [semantic versioning](https://semver.org/).

## [Unreleased]

- Span rows carry the span's status message as `status_message`, cut to its first 1,024 bytes: in
  `GET .../traces/{trace_id}`, its children pages, `GET .../spans` and search hits, and in the MCP tools get_trace,
  get_span_children, list_spans and search_spans. It is empty when the span set none and null while only the recent
  index holds the span; the SQL workspace's spans view holds the whole message. get_trace and get_span_payload say
  that the exceptions a span recorded are in the payload field `events`.
- Span rows say where their cost came from as `cost_source`, on the same REST rows and MCP tools: `calculated` from
  the price table, `provided` with the span, or `none` when it was not priced (no model named, a model the price
  table lacks, or no usage); null while only the recent index holds the span.
- Trace span rows carry the generation fields the server mapped into columns: `model_requested`, `provider`,
  `finish_reasons`, `prompt_name`, `prompt_version`, `version` and `completion_start_time` in
  `GET .../traces/{trace_id}`, its children pages and search hits; `model_requested` is also in `GET .../spans` and
  in the MCP tools get_trace, get_span_children, list_spans and search_spans. A generation that named only the
  request model has an empty `model` and its `model_requested`. Each field is empty when the span set none
  (`completion_start_time` is then null) and null while only the recent index holds the span.
- Span rows name the service that sent the span as `service_name` and `service_version`, from its resource's
  `service.name` and `service.version`: in `GET .../traces/{trace_id}`, its children pages, `GET .../spans` and
  search hits, and in the MCP tools get_trace, get_span_children, list_spans and search_spans. They are empty when
  the resource named none and null while only the recent index holds the span. The trace summary carries the head
  span's `service_name` and `service_version`, empty until the store serves the head span.
- The API reference says the MCP latency percentiles (`p50_us`, `p90_us`, `p99_us`) are estimates within 3.125% of
  the true value, so one can exceed the slowest call, and that exact values are in the SQL workspace.
- `compare_mcp_deploys` refuses a deploy that the server did not run in the window when that side has no calls:
  the answer is `validation_failed` with an error of code `unknown` at `baseline_deploy` or `candidate_deploy`
  whose message lists the server's deploys in the window, newest first and at most 10, and a server with no deploys
  in the window gets the error at `server`. In 0.1.4 such a deploy read as one with 0 calls and null latency. The
  REST compare endpoint still answers 0 calls for it.
- The input and output schemas of the MCP server's tools leave out the `uint32` and `uint64` formats, which standard
  JSON Schema validators do not know, so clients such as the official TypeScript MCP SDK logged a warning for each.
  Unsigned integers keep `"type": "integer"` and `"minimum": 0`.
- The descriptions of `list_mcp_servers`, `list_mcp_tools`, `get_mcp_tool` and `compare_mcp_deploys` say that
  their latency percentiles are estimates within 3.125% of the true value, and the latency in their output schemas
  adds that one can exceed the slowest call and that exact values are in the SQL workspace.
- Settings > Project has a Members section for project admins. It lists the people added to the project with their
  name, email and role, changes a member's role, removes a member after asking, and its Add member dialog gives
  someone in the organization a role on the project (Admin, Member or Viewer; Member by default). The picker leaves
  out people already listed and the organization's owners and admins, who are admins of every project. With
  "Only projects they're added to" chosen, the Organization page points there. In 0.1.4 people were added to a
  project only through `POST /api/v1/projects/{project_id}/members`.
- The Invite member dialog on Settings > Members takes an optional project and a project role (Admin, Member or
  Viewer; Member by default), which the person gets on that project when they accept. With Admin as the
  organization role the project picker is turned off and says that admins are admins of every project.
- Home tells someone in no project what to do and requests nothing: an organization owner or admin reads "This
  organization has no projects." with New project, and anyone else reads "You aren't in any project." with "Ask an
  organization owner or admin to add you to one." In 0.1.4 Home asked for a placeholder project's numbers and every
  card said the data was not in the project. Settings > Project and Settings > API keys use the same two titles.
- Create key on Settings > API keys has a checkbox for each of the five scopes (Ingest, Read, Write, Delete and SQL),
  each with a line on what it allows. Ingest, Read and Write start checked, a key needs at least one ("Choose at
  least one scope."), and the dialog sends the chosen `scopes` with every new key. In 0.1.4 every key made in the web
  UI had ingest, read and write, and a narrower key took `crucible admin create-key --scopes` or the API.
- Each active key on Settings > API keys has Edit scopes, which changes its scopes with
  `PATCH /api/v1/projects/{project_id}/api-keys/{key_id}` and the key's version in `If-Match`. Apps that use the key
  gain or lose those permissions within seconds. A key that changed since the list loaded refreshes the list, and
  the dialog shows the key's stored scopes and says to check them and save again.
- Deleting a project removes all of its data in the background, through a deletion request of kind `project` made
  with the deletion: its telemetry in every table, the minute rollups, the hourly rollup, the MCP deploys and the
  tool inventory included, then its remaining objects and its rows in Postgres (members, alert rules with their
  history, channels with their secrets, saved queries, SQL runs, exports, API keys, retention floor and salt).
  `DELETE projects/{project_id}` answers as before, and org owners and admins follow the purge with
  `GET projects/{project_id}/deletion-requests` under the deleted project's id. A partition is dropped whole only
  when no project, live or made later, can write there any more (it ends more than `ingest.max_event_age` before
  the oldest live project was made, and before now) and every project with rows in it is deleted; elsewhere the
  project's rows are deleted, so the rows of every other project stay.
- Rows of a deleted project that reach ClickHouse after its purge, from a server that was behind, cut off from
  Postgres or down, are deleted by the purge sweep within about an hour of landing for 30 days after the deletion,
  and within a day after that. The request stays completed and reports `late_purges`, counted each time such a
  purge has deleted rows, and `late_purged_at`, which the Settings list shows as late rows removed. One hourly pass
  covers about 7,000 projects deleted in the last 30 days, a pass that runs past its hour does not delay the next,
  and while a deletion still finds the project's rows the sweep checks the tables it has finished.
- A deleted project that the purge sweep cannot check holds back no other: its request shows the error and the
  failed attempts, after the reason a failed request already gives, the pass goes on, and the next pass checks it
  again.
- A table of a deleted project that the purge sweep cannot check holds back none of its other tables: the sweep
  purges what they hold, checks that table partition by partition when a check of the whole table fails, and names
  it in the request's error; a failed project deletion is finished only on a pass that checked every table.
- A purge of late rows that the store gives up on shows on the completed project deletion as `error`, with the
  table, the partition and the attempts, until a later purge there is verified; the purge sweep purges those rows
  again at its next pass.
- Rows of a deleted project that keep landing never fail its deletion: a purge that finds rows of the project that
  landed after its delete runs again without counting a failed attempt. While they keep landing, the request's
  `error` names the table, the partition and when rows were last found, and says that a server that cannot reach
  Postgres keeps accepting the project's revoked keys under `auth.pg_outage_mode = "fail_open"`. A project deletion
  that failed for good is finished by the purge sweep once no table holds a row of the project and the rows its
  deletes hid are removed from storage: its objects and its rows in Postgres go, and the request completes.
- While the object store refuses, a project deletion whose telemetry is removed stays `verified`, shows the error and
  the failed attempts, and the server tries again every 30 seconds, up to 8 attempts; then the request is `failed`,
  and once the store answers, the purge sweep finishes it at its next pass.
- Retention keeps a row that a live project writes late into a partition whose other rows have expired. In 0.1.4 the
  retention job dropped a partition once every project with rows in it had expired there, so a row that arrived
  later, such as a span that a server that was behind shipped late, went with the drop. Retention now drops a
  partition only when no project that keeps data there can still write into it: the partition ends more than
  `ingest.max_event_age` before now and before each such live project was made, with an hour on each side for server
  clocks, and every running server's clock is within 30 minutes of the Postgres server's clock. Everywhere else it
  deletes the expired rows, once per partition, and ClickHouse removes them from storage within 24 hours. With the
  default `ingest.max_event_age` of 400 days retention deletes rather than drops in practice; a lower
  `ingest.max_event_age` lets it drop partitions sooner.
- A deletion request completes once the server that holds the `lifecycle` lease has removed everything it can reach:
  the rows in Postgres, the export files' objects when an object store keeps them, and the export files on its own
  disk, where a project directory that the disk does not hold is nothing to remove. In 0.1.4 a deletion whose export
  file was on another server's disk, or whose export directory was gone, stayed `applied` with no error and its export
  unexpired: the removal of a file that was not there failed the last step at every run, every 30 seconds. Each server
  removes the export files on its own disk whose export expired or is gone, within 10 minutes while it runs and when
  it starts.
- A removal that keeps failing ends a deletion request as `failed` after 8 attempts, and `attempts` never goes past
  8. Its `error` names the server by its WAL epoch, the file or the object store's key prefix it could not remove, and
  what to do: once that is fixed, the purge sweep finishes a project deletion at its next pass, and a deletion of
  another kind is asked for again.
- A deletion by session removes the session's `session_rollup` rows on every day that holds them, and a deletion by
  user the user's `user_rollup` rows, also where an earlier deletion removed the spans of those days. In 0.1.4 a
  deletion by session that followed a deletion by user of the session's traces left the session's rollup rows of the
  days whose spans were gone, and a deletion by user after a deletion by session did the same to the user's.
- A project deletion counts every purge of the purge sweep that deleted rows in `late_purges`, also while it waits at
  `verified`, and its places count its own deletes only, so a completed request shows every table verified.
- During a rolling upgrade from 0.1.4 or earlier, which cannot read a project deletion request, no such request is
  made while a server of those versions runs or has reported within the last day: the deleted project's list of
  deletion requests shows it as pending and names each server it waits for, running or with the time of its last
  report. The server that holds the `lifecycle` lease makes it within a minute of the last such server being
  upgraded in place, or a day after the last one stopped reporting. Servers register their version as the release
  number followed by `+project-deletions`, and a server that registers a bare release number counts as one that
  cannot read the request.
- While a running server of 0.1.4 or earlier has not recorded a pending deletion request and a project deletion
  request exists, which such a server cannot read, the pending request's `error` names that server and says to
  upgrade or stop it, and the Settings list says: "A server of an earlier version can't read this request. Ask an
  operator to upgrade or stop it, and the request goes on by itself."
- Each server reports its clock with its heartbeat (Postgres migration `V13__node_clock` adds the column). While a
  running server's clock is more than 30 minutes from the Postgres server's clock, or a running server reports none,
  a project deletion deletes the project's rows instead of dropping partitions, and while it runs the log names the
  server and how far its clock is off. Keep every server's clock within an hour of the Postgres server's clock, for
  example with NTP.
- Going back to 0.1.4 after the first start of this version means restoring Postgres, so back it up first: once
  `V13__node_clock` is applied, 0.1.4 started with `--migrate` stays not ready, and once a project deletion request
  exists, a 0.1.4 server reads no deletion request and holds up every one of them until it is upgraded or stopped.
- A project deletion finds the partitions that hold the project's rows from ClickHouse's list of partitions and a
  check that stops at the first row of the project in each, so a project of any size is found. A read that keeps
  failing shows on the request as `error` with `attempts`, and the Settings list says that the server keeps trying.
- A project deleted on an earlier version is purged for good after the upgrade: the server that holds the
  `lifecycle` lease makes its deletion request of kind `project`, with `requested_by` set to `system:upgrade`.
  Restoring a Postgres backup does not bring that telemetry back, so copy out of ClickHouse, with the ClickHouse
  admin user, anything of such a project you still need before the first start of this version.
- From the moment a project is deleted, the notification outbox sends nothing to its channels.
- `POST deletion-requests` refuses the kind `project` with 422 and says to delete the project instead.
- The trace and span views label a status that was never set "No error", with the tooltip "The span reported no
  status", and a warning-level span "Warning"; "OK" means the span reported success.
- The span panel has a System tab with the span's system instructions.
- Every date and time the UI shows to the second names its time zone, and hovering one in the trace views shows it
  in UTC.
- The span Overview shows the span's status message, and on a failed span points to the Events tab for any exception
  it recorded.
- A span with token usage that the price table could not price, because it named no model or one the table lacks,
  reads "Not priced" instead of $0, and the span Overview says whether a priced span's cost came from the price table
  or was sent with the span.
- The Spans list shows the requested model when the provider reported none, and the span Overview shows the requested
  model, provider, finish reasons, prompt, version and time to first token.
- The span Overview, the trace header and a Service column on the Spans list show the service that sent the span.
- The MCP Tools page reads "Not recorded" where a tool's response size is unknown, instead of 0.
- The trace list, its live tail and the MCP server's list_traces show a trace whose spans include several without a
  parent once, headed by the earliest of them, as the trace page is; filters on head fields test that span.
- A trace sent with its public flag set (`crucible.trace.public`, or the public flag of an instrumentation library
  that Crucible maps) shows Public turned on, on its trace page and in `GET traces/{trace_id}`, until someone sets
  the flag; the trace list and the facts route show only flags that someone set.
- The MCP server's list_spans takes `order: "duration_desc"` to list the slowest spans first, and `min_duration_us`
  to keep spans at least that long.
- A dashboard widget, save or duplicate refused because a filter condition holds more than 512 values says so and
  how to fix it, a refused save names the widget, and the widget sheet stops at 512 values in one condition.
- The widget sheet on a dashboard no longer scrolls sideways.
- Chart y-axis labels such as 1,000 are no longer cut off at their first digit.
- `crucible migrate` and `serve --migrate` create Crucible's tables, users and row policies on a ClickHouse replica
  added to the cluster later, or rebuilt empty, also under its old name; the rows reach it by replication.
- A start without `--migrate` names such a replica and says to run `crucible migrate`.
- The repair waits for every replica, except a repair through the replica itself, and for the deployment's master
  key.
- `crucible migrate` and a start through a replica that holds none of Crucible's service users, while another replica
  does not answer, say to start that replica, rather than that the migrations ledger belongs to another ClickHouse.

## [0.1.4] - 2026-12-03

Exports of any size complete and long reads stay within ClickHouse's request limits, the trace page shows the
trace's own totals and fields, charts are drawn at their real size, an API key without the scope a request needs is
told which one and how to get it, and the web UI has a new sign-in page and plainer error messages.

### Exports and long reads

- Exports of 129 spans or more complete, over REST and MCP, in both formats. In 0.1.3 their payload lookups named a
  whole page of spans in one request, which ClickHouse refused under its default `http_max_fields` of 1,000, so they
  stayed `queued` and failed with `attempts_exhausted` after about 2.4 hours.
- Every statement Crucible sends stays within ClickHouse's default `http_max_fields`: a read above 950 fields is
  refused before it is sent with `query_too_broad`, and lists longer than 512 values are read 512 at a time.
- The span list, the filtered trace list and search return their rows while deletions wait to be applied, and an
  MCP read returns its rows for more than 128 servers of one capture source: each value list of a statement is one
  ClickHouse parameter, so no request passes the default `http_max_fields` of 1,000. In 0.1.3 ClickHouse refused
  these reads with long filters (a span list at its filter caps from 9 pending deletions) and with 129 servers.
- An export of up to 10,000 `trace_ids` reads them 512 at a time. In 0.1.3 more than 512 ids failed the page read.
- The trace list filter takes at most 256 values across its members; above that it answers 422
  `validation_failed` with `too_many_values`.
- ClickHouse's refusal of a request with too many fields (`Poco::Exception`, code 1000) is `query_too_broad` and is
  not retried, so an export that meets it fails at once with that code, as exports already did on the other
  guardrail refusals. In 0.1.3 it was `internal_error`.
- `get_export`, over REST and MCP, reports `attempts`, `waited_secs` while the export is queued or running, and
  `last_error`: what went wrong in the latest failed attempt, or why a failed export ended, and what to do.
- An `in` condition of a metrics filter holds 1 to 512 distinct values. `POST .../metrics/query`, which runs each
  dashboard widget, answers a longer list with 422 `validation_failed` and `too_many_values`, whose message says to
  split the values into several `in` conditions joined by `or`, and an empty list with 422 `validation_failed` and
  `invalid_value`; saving a dashboard widget whose query holds such a list is refused the same way. In 0.1.3 these
  queries answered 500 `internal_error` (ClickHouse refused a list above 512 values under its default
  `http_max_fields`), and dashboards saved such widgets.

### API keys and ingest

- A REST request whose API key lacks the scope that the route needs gets 403 `forbidden` with a message that names
  the missing scope, lists the scopes the key has, and gives the `crucible admin create-key --scopes` command and the
  `"scopes"` field of the API keys endpoint that make a key with it; a key on a route that no key may use is told to
  sign in. In 0.1.3 both read "this needs the `<permission>` permission on the project; ask a project admin", which
  stays the message for signed-in people.
- On `/mcp` and the compat media endpoint, an API key that the server knows but that lacks the scope a request needs
  (`read` for `/mcp` and for reading media, `ingest` for uploading media) gets 403 with the new problem code
  `key_scope_missing` and the REST API's message: the missing scope, the scopes the key has and how to make a key
  with it. In 0.1.3 it got 401 `unauthenticated` with the message for a key the server does not know ("check that it
  was copied whole and that the server lists it"), which unknown, revoked and expired keys keep.
- OTLP ingest refuses a known key without the `ingest` scope with 403 and a `google.rpc.Status` of code 7 on
  `POST /v1/traces` and the compat ingest routes, however the key is sent, and with `PERMISSION_DENIED` over gRPC,
  with the message that names the missing scope; `crucible_ingest_requests_total` counts these under the new outcome
  `forbidden`. In 0.1.3 they were 401 and `UNAUTHENTICATED` with the unknown-key message, counted as
  `unauthenticated`. On ingest, `/mcp` and compat media, a Basic pair whose two halves belong to different keys gets
  the mismatch message whatever the keys' scopes; in 0.1.3 it got the unknown-key message when the secret key lacked
  the scope.
- A request on the gRPC ingest listener that is not gRPC, such as an export from an SDK whose OTLP protocol is
  `http/protobuf`, gets 415 with a message that names `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL=grpc` (or
  `OTEL_EXPORTER_OTLP_PROTOCOL=grpc`) as the setting that sends gRPC. In 0.1.3 it named only the HTTP ingest listener.

### Trace page and trace API

- The trace page's header shows the same cost, tokens, duration and error count as the trace list: an agent span
  that reports its run's total usage is no longer added on top of its model calls, and a large trace's header covers
  the whole trace. In 0.1.3 the header added up the spans it had loaded.
- The trace page is titled with the trace name when one is set, as the trace list names the trace, with the root
  span's name below it, and its header shows the trace's user and session, each linked to its page, its environment
  and its release. In 0.1.3 the page showed only the root span's name.
- `GET /api/v1/projects/{project_id}/traces/{trace_id}` returns `summary`: the trace name, the head span's name,
  status, level, environment and release, the trace's start, duration, span and error counts, user and session, and
  its cost and token totals counted the way the trace list counts them, so a parent span that repeats its children's
  usage is counted once. It covers the whole trace, also when the response is paged, and is null when the response
  holds no span.
- The spans of a trace, the children of a span and search hits carry `input_truncated` and `output_truncated`:
  whether the span's input or output was cut at the size limit, null for a span that has not reached ClickHouse.
- A trace list row's `error_count` counts a span with an error status and an explicit level other than `error` as
  soon as the span is received. In 0.1.3 such a span counted only once ClickHouse stored it.
- The span panel's Attributes and Events tabs say "No attributes were recorded.", "No events were recorded.",
  "This span's attributes aren't stored." and "This span's events aren't stored.", in place of "was recorded" and
  "isn't stored".
- The span panel's Input and Output tabs say "The input was cut at the size limit, so it shows as text." only for a
  field the span reports as cut, and label other text "Text". In 0.1.3 every text value carried a notice that it
  might be JSON cut at the size limit.
- The trace page's timeline fits its card beside the span panel: its columns follow the timeline's own width instead
  of the window's. In 0.1.3 the Duration column was cut off in a window 1024 px wide.
- The trace timeline gives span names three fifths of its width from 640 px up, so a name such as
  `tools/call create_pull_request` shows in full at 1440 px; a name that is still cut, in the timeline or on an agent
  graph node, shows in full on hover.
- On the trace page, Add tag sits level with the New tag input, and the score form's fields line up at the top, with
  Add score level with their inputs and the comment box one line tall until it is resized.

### Charts

- The web UI's charts are drawn at the size they are shown, so axis labels stay at the label size on a wide chart
  and on a phone. A day or a week is drawn in hours and a month in days; bars have rounded ends, are at most 24 px
  wide, and are added together into whole clock intervals (15 minutes, 30 minutes, an hour) when they would be too
  thin; an empty bucket of a count is zero; and lines break where there is no data instead of drawing across it.
- Hovering or focusing a chart shows each series' value for that bucket in a tooltip beside the pointer, and the arrow
  keys, Home and End step through the buckets; the slider under each chart is gone. The duration axis reads in round
  units ("20 s", "1 min").
- An MCP tool's latency percentiles are drawn as one range per bucket, from p50 to p99 with p90 marked, which stays
  readable when a bucket holds a few calls.
- An MCP tool's series, on its MCP > Tools page and from `get_mcp_tool`, uses at most 200 buckets, so a day comes in
  quarter hours where 0.1.3 drew 288 five-minute buckets; a week stays in hours.

### Sign-in and web UI

- The sign-in, setup, invitation and reset pages have a new layout: two rounded panels fill the window, the form on
  the left, with icons in the email and password fields, and on wide screens a picture of Crucible on the right. On
  the sign-in page, sign-in providers follow the password form under "Or continue with", and a line says how a new
  person gets an invitation. Crucible shows the brand mark it shares with rightmodeler beside its name on these pages
  and in the sidebar, and uses it as the browser tab icon.
- Password and secret fields show and hide with an eye icon inside the field, level with the input, on the sign-in,
  setup, invitation and reset pages, in the Connect dialog and in the sign-in provider forms. The toggle keeps its
  name, such as "Show password", and reports its state with `aria-pressed`. In 0.1.3 the word "Show" ran past the
  field's edge.
- The web UI shows a request's code only beside an unexpected failure (a server fault, an unknown error, or an
  answer that is not from Crucible), as "If this keeps happening, give your administrator this code" with a Copy
  code button; a wrong password, a field to correct, a conflict, a missing permission or a rate limit shows none.
  In 0.1.3 every error printed a bare "Reference" id.
- An account menu holds who is signed in and Sign out, in place of the name and the Sign out button, so on a phone the
  header takes two rows: the menu, the project and the account menu, then the time range and Feedback.
- Dialogs keep their title and their actions in view: when a dialog is taller than the window, the fields between
  them scroll. In 0.1.3 Cancel and Create rule of New alert rule sat below the dialog's edge at 1440 by 900. On a
  phone, New alert rule and New dashboard keep a margin at both sides.
- The Traces list pages: Load more traces reads the next traces, as the Spans, Sessions and Users lists do. 0.1.3
  showed the newest 50 only.
- The SQL page's schema browser keeps column names on one line, shows an enum column as `Enum8` with its values on
  the line below, and gives the unit of the cost, duration and token columns. Result headers show the short type,
  with the full type on hover.

### Home

- The Set up card on Home marks each step from the project's state: Create an API key is done once the project has
  an active key, Send your first trace once spans arrive, Instrument an MCP server once MCP operations arrive on
  either side, and Invite your team once the organization has a second member. A step the viewer's role can't do,
  or that a server without a control plane doesn't offer, says who or what does it instead. In 0.1.3 every step
  stayed "To do".
- Each step to do on the Home Set up card links to where it is done: the project's API keys page, the Members page,
  and the guides to sending traces and to instrumenting an MCP server.
- The Home Set up card comes first on a project that has received no data, and it is hidden once every step is done
  or is one the viewer can't do.
- On Home, the sparklines of the five headline tiles sit level at the bottom of the tiles, also when a caption takes
  two lines.

### SDKs

- The TypeScript SDK emits one process warning (code `CRUCIBLE_EXPORT`) when an export first fails, naming the traces
  URL, the HTTP status and Crucible's message, for example the 401 for a key the server does not accept, or the
  connection error; later failures count in `stats().failed` without another warning.
- The Go SDK logs one line through the standard `log` package when an export first fails, with the traces URL, the
  HTTP status and Crucible's message, or the connection error; later failures count in `CurrentStats().ExportFailed`.
- The Rust SDK logs one `tracing` warning when an export first fails, with the traces URL and the exporter's error,
  which names the HTTP status; later failures count in `stats().failed`. In 0.1.3 the Go and Rust SDKs said nothing
  when exports on the background interval failed.
- The TypeScript SDK's MCP wrapper records the tools that a `tools/list` result names (each tool's name and input and
  output schemas, as `crucible.mcp.tools`), so for servers on the TypeScript SDK MCP > Tools shows each tool's schema
  hash and the Unused tab lists the listed tools that nobody called. In 0.1.3 the tab stayed empty for them.
- The TypeScript SDK classifies calls that the MCP SDK refuses before the tool's handler runs: arguments that fail the
  tool's input schema are `validation` errors and "Tool <name> not found" is `not_found`, both caller faults with
  JSON-RPC code -32602, so they leave tool error rates unless caller faults are included. In 0.1.3 refused arguments
  counted as tool failures (`tool_execution`) and an unknown tool as invalid arguments.
- The Python SDK classifies the same refusals from mcp 2.3, which answers them with `isError` results: "Unknown tool:
  <name>" is `not_found` and arguments that fail the tool's input model are `validation`, both caller faults with
  JSON-RPC code -32602.
- MCP tool errors recorded by the TypeScript SDK carry a message: the text of the result's first text block, which
  holds a thrown error's message, scrubbed and cut at 2 KiB as the Go and Rust SDKs and the proxy send it. MCP >
  Errors groups them by it and the Operation page shows it, where 0.1.3 showed "No message".
- MCP tool errors recorded by the Python SDK carry a message too: the text of the result's first text block, scrubbed
  and cut at 2 KiB. mcp keeps a raised exception's own text on the server, so the error of a tool that raised reads
  "Error executing tool <name>".
- The Python SDK cuts the error messages of MCP spans at 2 KiB on a character boundary, as the TypeScript, Go and
  Rust SDKs and the proxy do. 0.1.3 cut them at 8,192 characters.
- The Rust SDK's manifest declares `rust-version = "1.95"`, the minimum its README names, so cargo older than 1.95
  refuses the crate up front and names the version it needs. In 0.1.3 the build failed partway, with "use of
  unstable library feature `atomic_try_update`".

### Clustered ClickHouse

- With `clickhouse.cluster` set, a start refuses tables created for a single server on any replica that answers,
  before any statement runs on the cluster, and names the replica, its tables and the fix. In 0.1.3 the check read
  only the replica that `clickhouse.url` names, and the `ON CLUSTER` statements left another replica's
  single-server tables as they were.
- When the migrations ledger in Postgres records the step that creates Crucible's ClickHouse service users and
  ClickHouse holds none of them, as with a new cluster given a single-server deployment's Postgres, `crucible
  migrate` exits with 1 and a start stays not ready, both saying so and naming the fix: a Postgres database of its
  own for the new ClickHouse, or an empty ledger. `crucible migrate` blamed the master key in 0.1.3, or reported the
  migrations applied when no step had changed; a wrong master key keeps its own message.
- On a cluster with a replica down, each read of every replica (the existence probe, the checks of a deletion and of
  a partition drop, and the check before each migration step) tries the stopped replica once instead of three times,
  so it waits for one connection attempt instead of three.

### Logs

- Failed attempts of exports, alert evaluations and notification deliveries are logged at warn with their reason.
  In 0.1.3 they were logged at debug, which the server never showed.
- `RUST_LOG` filters the server's log, for example `RUST_LOG=info,crucible_jobs=debug`; unset, the log holds info
  and above. The Compose files pass it from the environment or `.env`.

### Releases

- The docs at a release's tag install that release: the release pull request writes the new version into every
  install command in the README, the docs and the SDK READMEs, and the SDK release workflow fails while one names
  another version. At the tags v0.1.1 to v0.1.3 the install commands name the previous release.

### Dependencies

- The server uses curve25519-dalek 5.1.0, which fixes RUSTSEC-2026-0620, a wrong result of scalar multiplication
  in the library's AVX-512 backend. Crucible's builds never enabled that backend, so 0.1.3 was not affected. The
  server also moves to pin-project-lite 0.2.19, since crates.io yanked versions 0.2.14 to 0.2.18.

### Upgrading

- 0.1.4 adds one Postgres migration, V12, which adds the column `last_error` to the export jobs table without
  rewriting any row. It adds no ClickHouse migration step and needs no new setting or grant. The first start with
  `--migrate`, as the Compose files start Crucible, applies it, and so does `crucible migrate`. With a backup taken, a
  deployment upgrades with the new image and a restart, as
  [operations](https://github.com/elm-os/crucible/blob/v0.1.4/docs/self-hosting/operations.md#upgrades) describes.
- Take a backup before the first 0.1.4 start, a trial start included, as
  [operations](https://github.com/elm-os/crucible/blob/v0.1.4/docs/self-hosting/operations.md#backups) describes: with
  Postgres, going back to 0.1.3 means restoring it. Once V12 is applied, 0.1.3 started with `--migrate` stays not
  ready and its `crucible migrate` exits with 1, both naming the migration it does not know. A 0.1.4 start that stays
  not ready has already applied V12 if Postgres answered it. Without Postgres there is no migration, and going back is
  the 0.1.3 image and a restart.
- The Compose files run `ghcr.io/elm-os/crucible:latest` unless `CRUCIBLE_IMAGE` names another image, so a deployment
  that leaves it unset moves to 0.1.4 at its next `docker compose pull`. Take the backup first, or set
  `CRUCIBLE_IMAGE` to a version to choose when to upgrade.
- With several servers, apply V12 first, with 0.1.4's `crucible migrate` or by starting one server with `--migrate`,
  and then replace each 0.1.3 server. A server started without `--migrate` waits for the ClickHouse steps but not for
  V12: until V12 is applied, its export requests fail, its export job uses up the attempts of queued exports, and
  deletion requests stop at their export step. A 0.1.3 server started with `--migrate` that restarts after V12 stays
  not ready. On a cluster, run 0.1.4's `crucible migrate` first: it shows the refusal of a replica that holds
  single-server tables before it applies anything.
- `RUST_LOG`, which 0.1.3 ignored, now filters the server's log. Check that none is left in the server's environment,
  such as a shell profile or a service definition, and keep `info` as the base level, for example
  `RUST_LOG=info,crucible_jobs=debug`. `warn` hides the lines that report applied migrations and an open ingest, and
  `error` also hides the first-run setup link, the reason a server is not ready and the lines that carry the codes the
  web UI asks people to report.
- Failed attempts of exports, alert evaluations and notification deliveries are logged at warn, so an alert on warn
  lines of the server's log also sees attempts that a retry later completes.
- Responses carry new fields: `summary` on a trace, `input_truncated` and `output_truncated` on spans, and `attempts`,
  `waited_secs` and `last_error` on an export. A client generated from the 0.1.4 OpenAPI document expects them, so
  upgrade the servers before such clients.
- A trace list filter of more than 256 values across its members answers 422 `validation_failed` with
  `too_many_values`, and a read that ClickHouse would refuse for its size answers 422 `query_too_broad`, not 500, and
  is not retried. A script that sends such a filter has to split it. A dashboard widget whose filter holds more than
  512 values in one `in` condition answers 422 when it runs, and its dashboard can't be saved until the list is split
  into several `in` conditions joined by `or`; in 0.1.3 such a widget worked only where ClickHouse's `http_max_fields`
  had been raised.
- With 0.1.4 an export no longer needs the 0.1.3 workaround that raised ClickHouse's `http_max_fields`. Keep the
  setting while you might go back to 0.1.3, and never set it below 1,000.
- An export that 0.1.3 ended as failed with `attempts_exhausted` stays failed; create it again.
- An MCP tool's series has at most 200 buckets, so a day comes in 15-minute buckets where 0.1.3 used five minutes: a
  script that reads the series takes the bucket size from `granularity`.
- The TypeScript and Python SDKs of 0.1.4 count MCP calls that the MCP SDK refuses, an unknown tool or arguments that
  fail the tool's input schema, as caller faults, which tool error rates leave out unless caller faults are included.
  A server's error rate can drop once its SDK is upgraded, so review the thresholds of MCP error-rate alert rules. The
  Rust SDK needs Rust 1.95 or newer. SDKs of earlier releases keep working with 0.1.4.
- A known API key without the scope a request needs gets 403 instead of 401 on `/mcp` and the compat media endpoint
  (problem code `key_scope_missing`) and on OTLP ingest (a `google.rpc.Status` of code 7, `PERMISSION_DENIED` over
  gRPC), and `crucible_ingest_requests_total` counts it under the new outcome `forbidden` instead of
  `unauthenticated`. A script or alert that reads a 401 or that outcome as a missing scope needs the new ones.
  Unknown, revoked and expired keys keep the 401.

## [0.1.3] - 2026-11-26

Crucible stores telemetry on a self-hosted replicated ClickHouse cluster as well as on a single server, and the SDKs
have the server's version and ship as packages with each release.

### Clustered ClickHouse

- Crucible runs on a self-hosted replicated ClickHouse cluster of one shard with several replicas and ClickHouse
  Keeper: `clickhouse.cluster` (`CRUCIBLE_CLICKHOUSE_CLUSTER`, `--clickhouse-cluster`) names the cluster, every
  table, user and row policy is created on every replica, each insert is stored on a majority of the replicas, and
  deletions count as applied and verified only once every replica has run them. ClickHouse Cloud is still refused at
  startup ([clustered ClickHouse](https://github.com/elm-os/crucible/blob/v0.1.3/docs/self-hosting/clustered.md)).
- `deploy/compose/compose.cluster.yaml` runs Crucible with two ClickHouse replicas, ClickHouse Keeper and Postgres,
  and `compose.cloud.yaml` passes `CRUCIBLE_CLICKHOUSE_CLUSTER` to the server.
- With `clickhouse.cluster` set, a start refuses a cluster that cannot hold the tables (an unknown cluster, several
  shards, missing macros, no Keeper, `distributed_ddl_use_initial_user_and_roles` off, no cluster secret, or tables
  created for a single server on the replica that `clickhouse.url` names) with the fix, and a migration step while a
  replica is down fails without being recorded and names the replica.

### SDKs

- The four SDKs have the server's version (the TypeScript SDK said 0.0.0 and the others 0.1.0), so the version in an
  SDK's User-Agent names the Crucible release it shipped with.
- Each release carries the SDK packages on its GitHub release: `elm-os-crucible-X.Y.Z.tgz` for TypeScript,
  `crucible_sdk-X.Y.Z-py3-none-any.whl` and `crucible_sdk-X.Y.Z.tar.gz` for Python and `crucible-sdk-X.Y.Z.crate`
  for Rust, and tags the Go module as `sdk/go/vX.Y.Z`.
- The SDK guides and READMEs install from the release: the package downloads, the Go module tag and, for Rust, a git
  dependency pinned to the release tag.
- The SDK packages and the Go module carry the MIT license text.

### Compatibility

- On ClickHouse 26.11 and newer, which refuse to kill a query that has already ended, cancelling a finished SQL
  workspace query succeeds again, as on earlier versions, and a read abandoned after its query ended no longer logs
  a failed kill.

### Upgrading

- A deployment of 0.1.2 on a single ClickHouse server upgrades with the new image and a restart, as
  [operations](https://github.com/elm-os/crucible/blob/v0.1.3/docs/self-hosting/operations.md#upgrades) describes:
  0.1.3 adds no Postgres migration and no ClickHouse migration step, changes none of the steps that 0.1.2 recorded,
  and needs no new setting or grant, so its first start applies nothing. From an older version the Upgrading notes
  of each version in between apply as well: from 0.1.1, the first migration runs the copy of migration step 0005
  that the notes of [0.1.2](https://github.com/elm-os/crucible/blob/v0.1.3/CHANGELOG.md#012---2026-11-25) describe.
  The `compose.cloud.yaml` of 0.1.3 passes `CRUCIBLE_CLICKHOUSE_CLUSTER` from `.env`; left out or empty, it keeps
  Crucible on one server.
- A single-server deployment goes back to 0.1.2 with the 0.1.2 image and a restart, since 0.1.3 migrates neither
  Postgres nor ClickHouse.
- An existing single-server deployment cannot be switched to a cluster in place. Once its ClickHouse server is a
  replica in a cluster, a start with `clickhouse.cluster` refuses the tables it holds, which were created for a
  single server: it names them and says to unset `clickhouse.cluster` or to point `clickhouse.url` at a cluster
  whose database `crucible` holds no tables. Crucible does not convert such tables or copy their rows.
- To run on a cluster, start a new deployment, with a Postgres database of its own, on a cluster whose replicas hold
  no tables in database `crucible` yet; Crucible looks for such tables only on the replica that `clickhouse.url`
  names. With the single-server deployment's Postgres, which records the migration steps applied to the single
  server, a start does not create the tables on the cluster, and `crucible migrate` exits with 1 saying that the
  ClickHouse service users refuse the master key. The new deployment starts without the single-server deployment's
  telemetry, projects, users and API keys, which stay with that deployment.
- Give a cluster all its replicas before Crucible's first start on it, as
  [adding a replica](https://github.com/elm-os/crucible/blob/v0.1.3/docs/self-hosting/clustered.md#adding-a-replica)
  says: Crucible creates its tables, users and row policies on the replicas in the cluster when each migration step
  applies, and not on a replica added later or rebuilt from an empty disk. A migration step also needs every replica
  up: a start with one down stays not ready, names it, and applies the step once it answers.
- The SDK packages now carry the server's version. The SDKs of this release, from its package downloads, the Go
  module tag `sdk/go/v0.1.3` or the git tag `v0.1.3` for Rust, are version 0.1.3 and send it in their User-Agent,
  which Crucible records as the SDK version of the spans they export. SDKs of earlier releases keep working with
  0.1.3 and report the version they were built with.

## [0.1.2] - 2026-11-25

MCP analytics over long windows read an hourly rollup, the web UI manages the organization and its sign-in
providers, the MCP proxy records the tool arguments and results you opt in to, export files can go to object storage,
and dashboard widgets and search take filters. The upgrade copies the MCP rollup once and goes back only through a
backup: read Upgrading below before you upgrade.

### MCP analytics

- MCP analytics over 12 hours or more (the MCP pages, their API routes and MCP tools, `mcp_ops` metrics and alert
  rules) read whole hours from a new hourly rollup, `mcp_tool_rollup_hourly`, which the shipper writes beside the
  minute rollup, and only the minutes at the window's edges from the minute rollup; the answers are the same.
- Migration step `0005_mcp_tool_rollup_hourly` adds the hourly rollup and copies the existing minute rollup into it
  once, the first time this version migrates (a start with `--migrate`, or `crucible migrate`).

### Sign-in and organization

- Settings has an Organization page for the organization's name, project access (every project, or only the projects
  someone is added to) and the allowed email domains, whose people join as viewers without an invitation once their
  sign-in provider verifies their address. Members and viewers read it; editing needs a screen at least 768 pixels
  wide.
- Settings has a Sign-in page that adds, edits, turns off and deletes GitHub, Google and OpenID Connect sign-in
  providers, replaces a client secret without ever showing the stored one, and copies the callback URL to register
  with the provider.
- Crucible refuses a change that would leave nobody able to sign in: turning off password sign-in while the sign-in
  page offers no provider, and turning off or deleting the last provider while password sign-in is off. The refusal
  (409 `conflict`) says what to turn on first.
- The Organization page has a password sign-in switch, and shows the refusal when password sign-in is the only way in.
- `crucible admin enable-password-login` turns password sign-in back on from the shell, for a deployment whose sign-in
  provider no longer signs anyone in; the server logs at start when nobody can sign in.
- Sign-in providers carry a version: `PATCH` and `DELETE org/auth-providers/{provider_id}` need it in `If-Match`, and
  the Sign-in page sends it and reloads a provider that changed meanwhile. Postgres migration
  `V11__auth_provider_version` adds the column.
- A sign-in provider's client ID and scopes, and an OpenID Connect provider's issuer, can be changed in place. An
  empty client secret is refused and never replaces the stored one, and a new issuer unlinks the provider's
  accounts, which link again through their verified email.
- A provider's allowed email domains apply at every sign-in, also to accounts linked before the list changed, and the
  sign-in page names the domains the provider allows. An account outside its provider's allowed domains that signed
  in on 0.1.1 is refused after the upgrade: add its domain to the provider, or have the person sign in another way.
- Sign-in providers can be declared in the configuration (`[auth_github]`, `[auth_google]`, `[auth_oidc]`), with
  their client secrets in files or environment variables. They are read-only on the Sign-in page and in the API, and
  removing one from the configuration turns it off, except while it is the last way to sign in: then its row stays on
  and the server logs at start what to do. A new `auth_oidc.issuer` unlinks the provider's accounts, as an edit on the
  Sign-in page does.

### MCP proxy and SDKs

- `crucible proxy` records the arguments and results of the tool calls a `--capture` rule (or
  `CRUCIBLE_PROXY_CAPTURE`) names, with the SDKs' rules: off by default, sampled per call, scrubbed with the shared
  rules and cut at 16 KiB per field unless the rule sets `max_bytes`, keeping no more than the cap plus 1 KiB of a
  value, and never on the forwarding path.
- The Python SDK encodes captured content without a step per JSON token: a result of 500 records took 0.4 ms
  instead of 5.2 ms per call on a laptop, with the same text as before.
- The TypeScript SDK writes runs of plain records with one serializer call and skips a scrub rule on text that lacks
  a pair of characters every match of it holds (a hexadecimal digit before a `:` for the ipv6 rule), so capturing
  500 records or 64 KiB of hexadecimal text costs about half as much, measured on a laptop.
- The Rust SDK's `flush` waits at most the export timeout in all, for the spans and the queued scores together; it
  waited as long again for the scores.
- The SDK conformance driver checks that Crucible keeps each span's captured content as sent, and a capability
  manifest can name the proxy as the sender (`"source": "proxy"`); the proxy passes the content-capture scenario in
  all four variants.
- The Python, Go and Rust SDKs skip a scrub rule on text that lacks a pair of characters every match of it holds, as
  the TypeScript SDK does (a digit before a `.` for the ipv4 rule), with the same scrubbed text as before.
- The Python SDK also skips a scrub rule on text without a run of the characters its matches are made of as long as
  its shortest match (14 digits, spaces and dashes for the card rule), so each shape of the capture-overhead scenario
  adds less than 1 ms per call on a laptop (64 KiB of hexadecimal text 0.6 ms instead of 1.3 ms), with the same
  scrubbed text.
- `crucible proxy` refuses a `--capture` rule whose `max_bytes` is above 8,323,072 (8 MiB less 64 KiB) and says so:
  a field captured at a larger cap might not fit the proxy's 8 MiB export buffer with its operation, which would then
  be dropped.

### Media and exports

- With object storage, export files go to the bucket under the project's prefix, and their download answers 303 with
  a presigned link that any server hands out; expiry and deletion requests remove the objects.
- The span panel has a Media tab, in place of the media section under each payload tab, that lists the media a span's
  input, output and metadata reference, with where each appears, and the media uploaded for the span; without object
  storage it says so and links the media guide.
- `GET projects/{project_id}/spans/{trace_id}/{span_id}/media` lists the media a span references.
- With `egress.mode = strict`, alert channels and webhooks cannot target the object store's endpoints.
- SeaweedFS and Garage join the Versity S3 gateway as tested object stores, and the media guide says what each one
  needs.
- With object storage, one server at a time sweeps the export objects, the one that runs the media collector, so a
  deployment lists every project's export keys once every 10 minutes, however many servers it has.

### Dashboards and search

- Each project runs at most 4 metrics queries at once on a server (`metrics.queries_per_project`), so a dashboard of
  many widgets takes turns: the other queries wait within their deadline instead of reaching ClickHouse together.
- A read made with an API key or through the MCP server that ClickHouse refuses because several servers together run
  as many such reads as it allows (`TOO_MANY_SIMULTANEOUS_QUERIES`) waits and is sent again within its deadline,
  instead of answering 503.
- A time series widget can draw as areas, beside lines and bars: a light fill under each series' line, with its
  dash, marker and table view.
- The widget sheet edits a widget's filters: a field of the metrics schema, is or is not, and a value, with the
  values the time range holds offered as suggestions.
- Search takes the filters of the span list, name included, as `filters` in its request, and the search page has the
  lists' filter bar. The lists, search and the MCP server's `list_traces` and `list_spans` read one filter object
  and refuse an invalid one alike: the same member, with the same code.

### Deletion

- Deleting a project deletes its dashboards with their widgets and its media records, and then every object under
  the project's key prefix in object storage.

### Ingest and storage

- The metric `crucible_shipper_task_microseconds_total{phase}` gives the shipper's time by what it was doing:
  reading the log, normalizing, building rows, encoding blocks, writing its own log records, waiting for inserts and
  idle.
- The shipper finds the first span of each new trace in one pass over a request. A request of 50,000 traces of one
  span each, whose parents it does not carry, as a service that exports only child spans sends, took 3.1 times as
  long to turn into rows as a request of one trace of 50,000 spans, and takes about 1.2 times as long, measured on a
  laptop.
- The shipper reads a request as soon as it is durable instead of looking for new requests every 5 ms, so at low load
  trace reads see a span up to 5 ms sooner after its acknowledgement.

### Migrations and startup

- The server that applies a migration step renews the migrations lease every 5 seconds while the step runs, so a
  server that starts meanwhile waits for it, also during a step that takes longer than the lease's 15 seconds, such
  as the copy of step 0005.
- A migration step whose content changed, such as steps 0001 to 0003 on an upgrade from 0.1.1, applies once and the
  ledger records its new content; it no longer applies again, with a warning, at every start.
- A start whose master key the ClickHouse service users refuse leaves a changed migration step for a start with the
  right key, so it no longer gives the SQL workspace's probe users that key's passwords.
- With Postgres, a server started without `--migrate` stays not ready and refuses ingest until the migrations ledger
  records every step of its version, and says to run `crucible migrate` or to start one server with `--migrate`.
- `crucible migrate` exits with 1 when a changed migration step waits for the master key the deployment was migrated
  with, and names the steps, why the key is refused and the key to run it with, instead of reporting the migrations
  as applied.
- A listener whose address is taken names the setting that moves it, for example `server.metrics_listen`
  (`CRUCIBLE_SERVER_METRICS_LISTEN`).

### Dependencies

- The `url` crate is 2.5.9, which fixes RUSTSEC-2026-0592: in 2.5.8, `Url::origin()` could overflow the stack on a
  nested `blob:` URL. Crucible calls it only on the object store endpoint from its own configuration, never on input
  from a request.

### Help and feedback

- The web UI's header has a Feedback menu whose two links open on GitHub in a new tab: "Ask a question or suggest an
  idea" (Discussions) and "Report a bug" (the issue templates). They send no referrer and add nothing to the address.
- `SUPPORT.md` and the docs page `docs/getting-help.md`, linked from the README, the docs index and `CONTRIBUTING.md`,
  say where to ask a question (Discussions Q&A), suggest an idea (Discussions Ideas) or report a bug (an issue), and
  what a bug report needs.
- The new issue page links to Discussions Q&A and Ideas and offers a blank issue to maintainers only, and the feature
  request form sends broad ideas to Discussions Ideas first.

### Upgrading

- Migrations only move forward: 0.1.1 started with `--migrate`, as the Compose files start it, stays not ready on a
  database that 0.1.2 has upgraded. Take a
  [backup](https://github.com/elm-os/crucible/blob/v0.1.2/docs/self-hosting/operations.md#backups) before the upgrade;
  going back means restoring it.
- The first migration of 0.1.2, at a start with `--migrate` or with `crucible migrate`, runs ClickHouse migration step
  0005, which copies the minute MCP rollup into the new hourly rollup once; a server that runs it stays not ready and
  refuses ingest until the copy has finished. The copy takes longer the more rows the minute rollup holds, and
  ClickHouse ends it after an hour:
  [operations](https://github.com/elm-os/crucible/blob/v0.1.2/docs/self-hosting/operations.md#upgrades) gives a rate
  to plan with, and says what to do when a copy does not finish.
- Leave the server running until the copy has finished: a copy cut off by a stop or a restart leaves step 0005
  unfinished, and the next start stays not ready until you end the copy and empty the table, as operations says.
  With the Compose files the `ready` service reports unhealthy about three minutes into a longer copy, while the
  copy goes on; follow `docker compose logs crucible` instead of restarting.
- Stop every 0.1.1 server first: an MCP call that 0.1.1 stores after the copy reaches only the minute rollup, so
  reads over 12 hours or more leave it out. Then start one server with `--migrate`, as the Compose files do, or run
  `crucible migrate`, before the other servers. With Postgres, a server started without `--migrate` stays not ready
  and refuses ingest with 503 until the migrations ledger records step 0005.
- With Postgres, the first migration also applies ClickHouse migration steps 0001 to 0003 once more, because they
  now cover the new table, and warns for each that the ledger records it with other content; later starts apply
  nothing.
- Without Postgres there is no migrations lease and no ledger to wait for: start the other servers only once the
  first one answers ready, so that none ships or migrates while it copies.
- A sign-in provider's allowed email domains now apply at every sign-in, so an account outside them that signed in
  on 0.1.1 is refused. Add the domains such accounts use to the provider, on the Sign-in page of Settings or in
  `allowed_domains` of its configuration section, or have those people sign in another way.
- `PATCH` and `DELETE org/auth-providers/{provider_id}` now need `If-Match` with the provider's `version`, and
  answer 428 `precondition_required` without it: a script that changes or deletes sign-in providers through the API
  has to read the provider first and send its version.
- With object storage, new export files go to the bucket from the first start of 0.1.2, and their download answers 303
  with a presigned link, so a script that downloads them has to follow redirects (`curl -L`). The store has to accept
  multipart uploads, and a lifecycle rule for incomplete multipart uploads removes what a stopped server leaves
  ([media](https://github.com/elm-os/crucible/blob/v0.1.2/docs/self-hosting/media.md#export-files)). Export files
  written before stay on the server's disk until they expire.
- Each project now runs at most 4 metrics queries at once on a server (`metrics.queries_per_project`). A widget that
  gets no turn within its deadline, 12 seconds for most widgets, answers 504 `query_timeout`: on dashboards of many
  slow widgets, raise the setting.

## [0.1.1] - 2026-11-21

Trace reads stay fast while data is arriving, the MCP server lists spans, sessions and users, the Go SDK scrubs
captured content off the request path, and the web UI, compatible SDKs and deletion get fixes.

### Performance

- Telemetry reads leave ClickHouse's column statistics out of their planning (`use_statistics = 0`). On ClickHouse
  26.8, the version the Compose file ships, every insert or merge made reads that plan with statistics, such as
  trace by id's, load the statistics of every part of the table until the next refresh, five minutes later, so
  under live ingest they always paid for them: trace by id measured 124 ms p50 after an insert, and 35 ms without
  them, on a laptop.
- Trace by id reads a trace's spans and its facts together, and the trace list reads the facts of a page together,
  so each waits for fewer ClickHouse round trips.
- Reads by API keys and the MCP server wait for one of the 16 ClickHouse statements their identity may run at once,
  instead of answering 503 `telemetry_store_unavailable` when more are asked for at the same time.

### Web UI

- The dashboard editor sets the side, the capture source and whether caller faults count for a widget over MCP
  operations. The sheet's field for what a widget reads is called Data.
- The retention page keeps saying that the settings changed since the page loaded after it reloads the stored values,
  until you edit them, also when the change was a shortening you confirmed.
- The project menu shows a name changed in another session as soon as the project settings page reads the project
  list.
- The SQL page sends you to sign in when your session ends, and back to the page afterwards, as every other page does.

### Ingest and compatibility

- Without object storage, the media endpoint of compatible SDKs answers with both ways to keep their media, the SDK
  setting that keeps media inline or the server's object storage settings; the server names the SDK setting at
  startup and logs the warning at the first refusal.
- Function-call spans from the Go SDK of a supported evaluation product are recognized by their instrumentation
  scope name, and are mapped as that product's traffic.

### Retention and deletion

- A server that starts reads from Postgres only the deletion requests made after the oldest data in its write-ahead
  log arrived, not every request ever made, before it sends that data to ClickHouse.
- The metric `crucible_shipper_deletion_drops_total{kind}` counts the spans, MCP operations and facts that the
  shipper dropped before ClickHouse because a deletion request selects them.

### MCP and SDKs

- The MCP server's `list_spans`, `list_sessions`, `list_users` and `list_user_sessions` tools list a window's
  spans, sessions and users, and `list_traces` and `list_spans` take the filters of the REST trace and span lists.
- `crucible proxy` records the error message of a failed operation, scrubbed with the shared rules and cut at 2 KiB,
  and the keyed hashes of a multi-round exchange's `requestState`, as the SDKs do.
- The Go SDK scrubs captured arguments and results, error messages and handle ids off the request path, on its
  export goroutine, so capture no longer adds the scrubbing time to a call.
- The Rust SDK's `flush` and `shutdown` keep to the export timeout when an export to a stalled collector is already
  in flight.

## [0.1.0] - 2026-11-20

The first release of Crucible: open-source, self-hosted observability and analytics for AI agents and MCP
servers, built in Rust and engineered for speed and throughput. One binary ingests OpenTelemetry traces and serves
the web UI, the REST API and an MCP server. ClickHouse stores the telemetry and Postgres runs the control plane.

### Ingest and storage

- OTLP trace ingest over HTTP (protobuf or JSON, optionally gzip) on ports 4318 and 8080, and over gRPC on 4317.
- Every request is appended to a write-ahead log and acknowledged only after its commit group is synced to disk.
  Each batch reaches ClickHouse with a deduplication token derived from its log position, so a retry never stores
  a span twice. A batch ClickHouse rejects is quarantined on disk, not dropped.
- Fixed byte budgets for memory, with 429 or 503 and Retry-After under load instead of dropped data.
- Ingest's blocking work (decompression, scanning and frame compression) runs under one CPU budget of first-come
  permits, so a burst of large requests queues instead of oversubscribing the machine.
- Recent spans are served from memory, so a trace can be read as soon as it is acknowledged. During a ClickHouse
  outage, the trace list and trace detail answer from memory and say the answer is partial.
- Mappings for the OpenTelemetry GenAI and MCP semantic conventions and for popular instrumentation libraries,
  with compatible ingest paths for other platforms' OTLP exporters ([integrations](docs/integrations/)).
- Cost calculated from usage with a built-in price table, in exact integer arithmetic, when the client sends none.
- Spans older than a project's retention horizon, or than the maximum event age, are rejected through OTLP partial
  success.
- Single-node ClickHouse 26.3 or newer for telemetry, and Postgres 15 or newer for the control plane.

### Explore

- A web UI embedded in the binary: a home overview, traces with a timeline and an agent graph, spans, sessions,
  users, full-text search, and a payload viewer that loads large payloads by byte range.
- Tags, flags, feedback scores and corrections, written through the same durable path as spans. The trace list's tag
  filter matches a trace's current tags, edits included, and feedback also accepts a project's public key, for
  browser clients.
- A REST API under `/api/v1`, described by an OpenAPI 3.1 document (`crucible openapi`).
- A read-only SQL workspace, isolated per project by ClickHouse users, row policies and quotas, with saved queries
  and CSV, JSON lines and Parquet downloads.
- A metrics query API over spans and traces.
- Dashboards over the metrics query: built-in starters for an agent overview, cost and tokens, latency, errors and
  MCP servers, and your own, edited on a 12-column grid by pointer or keyboard, with stat, time series, bar, table
  and Markdown widgets.

### MCP

- Every MCP operation is stored with its method, target, error class, latency and capture source, and an agent's
  tool call links to the server-side span through trace context. Both MCP protocol eras are supported.
- MCP analytics for the server or the client side: servers, tools, errors, clients, users, sessions, operations,
  deploys and deploy comparison, with p50, p90 and p99 latency and caller faults counted apart.
- Alert rules on MCP calls, error rate (caller faults excluded), error count and latency percentiles.
- `crucible proxy stdio` and `crucible proxy http` record an MCP server's calls with no code changes, forward its
  traffic byte for byte, and keep the session working when Crucible is unreachable.
- Crucible's own MCP server at `/mcp`, with tools to list and search traces, read spans and payloads, create
  exports, and read MCP analytics (servers, tools, errors and deploy comparison).
- SDKs for TypeScript, Python, Go and Rust in [`sdk/`](sdk/), with agent helpers, feedback scores sent off the
  caller's path, and MCP server wrappers. They install from the repository.

### Platform

- Sign-in with email and password, and with GitHub, Google or any OpenID Connect provider added through the API.
  The first owner is created through a one-time setup link or `crucible admin init`.
- Organizations, projects, organization and project roles, invitations, and project API keys with scopes.
- A project settings page with the project's name, slug and id, and renaming for project admins.
- Alert rules on span and trace measures, delivered to Slack, email and signed webhooks under an egress policy.
- Exports in `crucible-jsonl` and `otlp-json` through the API, the UI, the MCP server and `crucible export`.
- Per-project retention settings and deletion requests by trace, user or session. A deletion also applies to data
  still in the write-ahead log, so a replay after a restart never inserts what it deleted.
- Optional media on S3-compatible object storage: presigned uploads and downloads, deduplication by content, the
  compatible media endpoint, and hourly collection of unused objects. Without a store, media stay inline in payloads.

### Distribution

- The container image `ghcr.io/elm-os/crucible` for linux/amd64 and linux/arm64, with SBOM and provenance
  attestations.
- Binaries for Linux and macOS, plus Windows for development, with shell and PowerShell installers. The
  write-ahead log's durability holds on Linux and macOS.
- Docker Compose files that run Crucible with a bundled ClickHouse and Postgres, or against your own
  ([self-hosting](docs/self-hosting/)).

### Known limits

- Crucible ingests OTLP traces; OTLP logs and metrics are answered with 404.
- ClickHouse Cloud and clustered ClickHouse are refused at startup.
- MCP analytics reads a minute-grain rollup, so windows of a week or more take seconds.
- Sign-in providers and organization settings are managed through the REST API, not the UI.
