# Retention and deletion

Each project keeps its data for as long as its retention settings say, forever by default. Data can also be deleted
on request: a list of traces, or everything of one user or one session, and deleting a project deletes all of its
data. All of this needs the control plane (Postgres).

## Retention

A project has three settings, all in days. Project admins change them in **Settings**, **Retention**, or through
`PUT /api/v1/projects/{project_id}/retention` ([API](../api/README.md)).

| Setting | Field in the API | What it keeps |
|---|---|---|
| Keep data for | `retention_days` | Everything of the project, counted from when each span started. Empty (`null`) keeps data forever, the default |
| Keep inputs and outputs for | `payload_retention_days` | Span inputs, outputs, attributes and the other large fields, and corrections. At most `retention_days`; empty keeps them as long as the data |
| Keep MCP arguments and results for | `mcp_content_retention_days` | The captured arguments and results of MCP operations. At most `retention_days`; empty keeps them as long as the data |

- Reads hide expired data when the setting is saved: the API, the UI, the MCP server and exports stop showing data
  older than the cut-off at once. The SQL workspace follows within 5 minutes, when the job that keeps each project's
  ClickHouse user rewrites the project's row policies ([SQL workspace](sql-workspace.md#provisioning)).
- Shortening retention applies to the data already stored. Lengthening it never brings back data that a shorter
  setting already hid; `GET .../retention` reports what stays hidden in `hidden_before`.
- Ingest refuses spans older than the cut-off: a span that started before it is rejected through OTLP partial
  success, as one that started more than 400 days ago is
  ([sending traces](../guides/sending-traces.md#what-an-acknowledgement-means)), so expired data is not stored
  again. Every server applies a changed setting within 5 seconds.
- The retention job runs hourly on the server that holds the `lifecycle` lease, at day boundaries in UTC. It drops a
  whole partition only when every project with rows in it has expired there and no project that keeps data there can
  still write a row into it: a server that was behind can ship a span late, and ingest takes a span that started up
  to `ingest.max_event_age` (400 days) before it arrived. So the partition must end more than `ingest.max_event_age`
  before now, and before each live project that keeps data there was made, with an hour on each side for server
  clocks, and every running server's clock must be within 30 minutes of the Postgres server's clock. Everywhere else
  the job deletes the expired projects' rows, which keeps every row that lands later. Each partition is deleted once,
  and ClickHouse removes the deleted rows from storage, which gives their space back, within 24 hours. With the
  default `ingest.max_event_age`, retention deletes rows rather than dropping partitions in practice; a lower
  `ingest.max_event_age` lets it drop partitions sooner.

## Deletion requests

A deletion request removes data from a project for good:

| Kind | Selects | Who may request it |
|---|---|---|
| `trace` | 1 to 10,000 trace ids | Project members and admins; keys with the `delete` scope |
| `user` | Every trace of one `user_id`, with its facts and MCP operations | Project admins; keys with the `delete` scope |
| `session` | Every trace of one `session_id`, with its facts and MCP operations | Project admins; keys with the `delete` scope |
| `project` | Everything of the project | Made by deleting the project ([below](#deleting-a-project)) |

Request one of the first three in **Settings**, **Retention**, **Delete data**, or with
`POST /api/v1/projects/{project_id}/deletion-requests`. A deletion is point in time: data received after the
request is new data and is kept.

A request moves through these states, which the settings page shows with the place-by-place progress:

| State | Shown as | What holds |
|---|---|---|
| `pending` | Hidden | The data is hidden from every page, API answer and MCP tool answer: at once on the server that took the request, within 5 seconds on the others. The servers are recording the request in their write-ahead logs |
| `logged` | Deleting | Every server has recorded it; the deletes are running |
| `applied` | Deleted | Every place reports its delete done, and the data is gone from every read, the SQL workspace included |
| `verified`, `completed` | Removed | Each place was counted again and is empty, and the deleted rows are removed from storage |
| `failed` | Failed | A step ran out of attempts; the request's `error` says which and what to do, and so does the server log. Some of the data may be readable again. A project deletion still finishes once no table holds a row of the project ([the purge sweep](#the-purge-sweep)) |

The places a request reaches are the span tables, the trace heads and trace statistics, the session and user
rollups, the four fact tables (scores, tags, flags, corrections), the MCP operations and their arguments and
results, export files made before the request, which expire and are removed (from the object store once the
expiry is recorded, when export files are kept there), and with an object store, the uses of media by the traces
deleted: media follow `payload_retention_days`, and an object is removed once nothing uses it
([media](media.md#deletion-and-retention)). The minute rollups that power charts and alerts, and the hourly rollup
of MCP calls, hold counts with no user, session or content, and are kept, unless the whole project is deleted. A
deletion by session removes the session's rollup rows on every day that holds them, and a deletion by user the
user's, also where an earlier deletion removed the spans of those days.

A request is `completed` once the server that holds the `lifecycle` lease has removed everything it can reach: the
rows in Postgres, the export files' objects when export files are kept in an object store, and the export files on
its own disk. A project directory that its disk does not hold has nothing to remove. Without an object store, an
export file is on the disk of the server that wrote it, and every server removes the files on its own disk whose
export expired or was removed: within 10 minutes while it runs, and when it starts again after a stop. Such a file is not reachable through Crucible once its export has expired or is gone. A removal
that keeps failing ends the request as `failed` after 8 attempts, with an `error` that names the server by its WAL
epoch, what it could not remove and what to do; `attempts` never goes past 8. After a failed request of kind
`trace`, `user` or `session`, fix what the error names and ask for the deletion again: the new request removes what
this one could not.

A request also reaches data that is not in ClickHouse yet. Spans received before the request that still wait in a
server's write-ahead log, because ClickHouse was slow or unreachable, are dropped before they are sent, and the
in-memory index of recent spans forgets them at once. A replay of the log after a restart therefore never stores
deleted data again.

Typically a request reaches `applied` within minutes, once every server's write-ahead log has passed it, and
physical removal follows within 24 hours. A server that is down does not hold a request back. When it starts again
it reads from Postgres every deletion request made after the oldest data in its write-ahead log arrived, before it
sends ClickHouse the data it had not sent yet, so it does not store again what a request deleted while it was down.
Older requests are left out, because a deletion selects only data received before the request. Until Postgres
answers, the server keeps accepting data into its write-ahead log and sends nothing. An export reads the stored
rows, so an export made while a request is still `pending` or `logged` can include the data it names.

## Deleting a project

An org owner or admin deletes a project with `DELETE /api/v1/projects/{project_id}`, signed in: the request carries
the session cookie, the session's CSRF token as `X-Crucible-CSRF`, the server's address as `Origin`, and the
project's `ETag` as `If-Match` ([API](../api/README.md#authentication)). From a shell, with `CRUCIBLE_URL` set to
the address you open the UI at (`server.public_url` when it is set) and the project's id from **Settings**,
**Project** (**Copy id**):

```sh
CRUCIBLE_URL=http://127.0.0.1:8080
PROJECT_ID=01a1f633-d59a-7014-8007-ae2dcfb94996
CSRF=$(curl -s -c cookies.txt -X POST "$CRUCIBLE_URL/api/v1/auth/login" \
  -H 'Content-Type: application/json' -H 'X-Crucible-CSRF: prelogin' -H "Origin: $CRUCIBLE_URL" \
  -d '{"email": "you@example.com", "password": "your password"}' | sed -n 's/.*"csrf_token":"\([^"]*\)".*/\1/p')
ETAG=$(curl -s -b cookies.txt -D - -o /dev/null "$CRUCIBLE_URL/api/v1/projects/$PROJECT_ID" \
  | tr -d '\r' | grep -i '^etag:' | cut -d ' ' -f 2)
curl -s -b cookies.txt -X DELETE "$CRUCIBLE_URL/api/v1/projects/$PROJECT_ID" -w '%{http_code}\n' \
  -H "X-Crucible-CSRF: $CSRF" -H "Origin: $CRUCIBLE_URL" -H "If-Match: $ETAG"
```

The last command prints `204`. Without `If-Match` the answer is 428 `precondition_required`, and with an `ETag`
that is no longer the project's, 412 `precondition_failed`: read the project again.

Deleting a project guarantees:

- **Reads hide it at once.** The answer comes at once and the project leaves every list. No page, API answer, MCP
  tool answer, export or SQL query reads its data from then on, and its API keys stop working on every server
  within 5 seconds.
- **Its rows are removed within the deletion window.** Every row it holds in ClickHouse is deleted once every
  server's write-ahead log has passed the deletion, typically within minutes, and removed from storage within 24
  hours. Its rows in Postgres go next.
- **A late row is removed within about an hour of landing.** A row of the project that reaches ClickHouse after the
  purge, from a server that was behind, cut off from Postgres or down, is deleted at the next hourly sweep, a minute
  or so after the hour at most, and removed from storage within 24 hours after that. The sweep looks at each project
  hourly for 30 days after its deletion, and daily after that. One hourly pass covers about 7,000 projects deleted in
  the last 30 days ([below](#the-purge-sweep)).
- **No other project loses a row.** The purge drops a whole partition only where no project can write any more;
  everywhere else it deletes only the deleted project's rows. This counts on every server's clock being within an
  hour of the Postgres server's clock, and the server that holds the `lifecycle` lease checks it.

Its dashboards with their widgets and its media records go with it, and with an object store every object under the
project's key prefix is deleted next ([media](media.md#deletion-and-retention)). A trace that records media in the
project while it is being deleted makes the request answer 503 `control_plane_unavailable` with `Retry-After` and
delete nothing; send it again.

The rest of the project's data goes in the background, through a deletion request of kind `project` that the
deletion makes in the same transaction:

1. Every server records the request in its write-ahead log within 5 seconds, and data of the project that still
   waits there is dropped before it is sent.
2. Once every server's write-ahead log has passed the request, every table of the project is emptied: spans and
   their payloads, trace heads and trace statistics, MCP operations with their arguments and results, the four fact
   tables, the session and user rollups, the minute rollups, the hourly rollup of MCP calls, the MCP deploys and the
   tool inventory. The server finds the partitions that hold the project's rows from ClickHouse's list of
   partitions and a check that stops at the first row of the project in each, so a project of any size is found. If
   ClickHouse does not answer, the request shows the error and how many attempts failed, and the server tries again
   every 30 seconds.
3. A partition is dropped whole only when no project can write there any more and every project with rows in it is
   deleted. Ingest takes no span that started more than `ingest.max_event_age` (400 days) before it arrived, and a
   fact takes the start time of a span its project sent, so no project writes into a partition that ends more than
   400 days before the oldest live project was made, or more than 400 days ago for a project made later. An hour on
   each side allows for server clocks, so every server's clock must be within an hour of the Postgres server's clock.
   Each server reports its clock with its heartbeat, every 5 seconds. While a running server's clock is more than 30
   minutes from the Postgres server's clock, or a server reports none, nothing is dropped, and while a project
   deletion runs the log warns with that server's WAL epoch and how far its clock is off. Every other partition gets a
   delete of the project's rows, which keeps the rows of every other project, also those written while the deletion
   runs. In practice a partition is dropped only when its data is more than 400 days older than every live project.
4. After the next mask cycle, within 24 hours, every table is checked to hold no row of the project and no deleted
   row on disk, and the request is `verified`. A partition that holds rows of the project again, rows that landed
   after its delete, gets the delete again; this never counts as a failed attempt, so rows that keep landing, from a
   server cut off from Postgres for example, keep the purge going until they stop, and never fail it. While they
   keep landing, the request's `error` names the table, the partition and when rows were last found there, and says
   that a server that cannot reach Postgres keeps accepting the keys it last loaded, the project's revoked keys among
   them, under `auth.pg_outage_mode = "fail_open"` (the default): check that every server reaches Postgres. The
   `error` goes once the request is `verified`.
5. Then the project's export files on the disk of the server that holds the `lifecycle` lease and every object left
   under its key prefix are removed, and so are its rows in Postgres: memberships, alert rules with their state and
   history, notification channels with their sealed secrets, saved queries, SQL runs, exports, the revoked API keys,
   its retention floor and its salt. The request is `completed`. Export files on another server's disk go at that
   server's own sweep, as for any deletion ([above](#deletion-requests)). While the object store refuses, the request
   stays `verified`, shows the error with how many attempts failed, and the server tries again every 30 seconds:
   check that the object store is reachable and that the server's credentials may list and delete objects under the
   project's key prefix. After 8 failed attempts the request is `failed`, and once the store answers, the purge sweep
   finishes it at its next pass.

From the moment of deletion nothing runs for the project: its alert rules are not evaluated, nothing is sent to its
channels, an export waiting to run ends with `project_deleted`, and the SQL workspace drops the project's ClickHouse
user at its next pass. The project's row and its deletion requests stay in Postgres, so that a server that was down
reads them before it sends anything of the project it still holds.

Org owners and admins follow the purge with `GET /api/v1/projects/{project_id}/deletion-requests`, under the deleted
project's id: the request of kind `project` lists each table with its own deletes, as any deletion request does, and
the place `control_plane` once the Postgres rows are gone. `late_purges` counts how many times a purge of the purge
sweep deleted rows that landed after the purge, one per partition each time, in any state of the request, and
`late_purged_at` says when it last did; a completed request stays `completed`. Nobody else can read a deleted
project's requests.

A project deleted on an earlier version has no such request. After the upgrade, once no server of 0.1.4 or earlier
runs or has reported within the last day ([below](#rolling-upgrades-from-014-or-earlier)), the server that holds the
`lifecycle` lease makes it, with `requested_by` set to `system:upgrade`, and the project's data goes as above, for
good. The same holds for a project that a server still on the earlier version deletes during a rolling upgrade.

### The purge sweep

Rows of the project can still reach ClickHouse after the purge. A server takes data of the project in the seconds
before its key snapshot has the deletion, a server that cannot reach Postgres keeps accepting the keys it last loaded
under `auth.pg_outage_mode = "fail_open"` (the default), a server that stopped reporting in sends data it took before
the deletion after the purge stopped waiting for it, and a server that was down sends its write-ahead log when it
starts again. The purge sweep, a job on the server that holds the `lifecycle` lease, checks every table of each
deleted project for such rows, hourly for 30 days after the deletion and daily after that, and deletes what it finds.
While a deletion is still finding where the project's rows are, the sweep checks the tables it has finished.
`auth.fail_open_max` bounds how long a server keeps accepting keys without Postgres, and `fail_closed` refuses secret
keys after 5 seconds.

- **Scale.** A deleted project with no late rows costs 17 checks, one per table, plus one per partition of a table
  that holds late rows. The sweep sends at most 1,000 checks every 30 seconds, so one hourly pass covers about 7,000
  projects deleted in the last 30 days. With more, a pass takes longer than an hour and each project is checked once
  per pass, and the daily pass over older deletions gets only the checks that an hourly pass leaves when it
  finishes, so it takes longer too.
- **A table that cannot be checked holds back no other.** A check reads past the rows that the project's deletes
  hide until the mask cycle removes them, so the check of a whole table can run out of time where the check of one
  partition does not: when it fails, the sweep checks that table partition by partition. A table it still cannot
  check is named in the request's `error`, after anything the request showed before, with one more failed attempt
  (`attempts` stays at most 8); the sweep purges what the project's other tables hold, goes on with the next project,
  and checks that table again at its next pass. Once a pass checks every table, the error goes. The same holds for a
  project that cannot be checked at all, or whose objects the object store refuses to remove. A pass that runs past
  the end of its hour does not delay the next one.
- **Every late purge is counted, and one that was given up shows.** `late_purges` counts the purges that deleted
  rows. A purge of late rows that ClickHouse refuses until it runs out of attempts leaves the completed request an
  `error` that names the table, the partition and the attempts; the sweep purges those rows again at its next pass,
  and the error goes once a later purge of that table and partition is verified.
- **A failed project deletion still finishes.** If a step of the purge ran out of attempts, the request is `failed`,
  says which step, and the sweep keeps checking the project. Once a pass checks every table, no table holds a row of
  it and the rows its deletes hid are removed from storage, at the mask cycle after the last of them, the sweep
  removes the project's objects and its rows in Postgres, as step 5 does, and the request is `completed`.

### Rolling upgrades from 0.1.4 or earlier

Servers of 0.1.4 and earlier cannot read a deletion request of kind `project`, and one such request would stop them
from reading any deletion request. A server that is cut off from Postgres keeps running, and one that stopped can
start again with what its write-ahead log holds. So while a server of one of those versions runs, or reported within
the last day, no project deletion request is made:

- Deleting a project still answers at once, hides the project and revokes its keys. The deleted project's list of
  deletion requests shows its request of kind `project` as `pending`, with an `error` that names each server it
  waits for by its WAL epoch and version, as running or with the time of its last report.
- Upgrade each server in place, keeping its data directory: it registers again under the same WAL epoch, with its
  new version, and stops holding the purge within a minute. A server retired without an upgrade, or started with a
  new data directory, holds the purge for a day after its last report.
- Once no such server runs or has reported within the last day, the server that holds the `lifecycle` lease makes
  the request at its next run, within 30 seconds, under the id the list showed and with `requested_by` set to
  `system:upgrade`, and the purge runs as above.
- Each server registers its version in Postgres every 5 seconds: an earlier server registers its bare release
  number, such as `0.1.4`, and a later one its release number followed by `+project-deletions`. Any server that
  registers a bare release number counts as an earlier one.

Once a project deletion request exists, do not start a server of 0.1.4 or earlier against the same Postgres. It
cannot read the deletion requests, so it records none of them: it ships nothing and holds up every deletion request
until it is upgraded or stopped. While it runs, each pending deletion request that it has not recorded, in any
project, has an `error` that names it by its WAL epoch and version and says to upgrade or stop it, and the
**Deletion requests** list in **Settings**, **Retention** says "A server of an earlier version can't read this
request. Ask an operator to upgrade or stop it, and the request goes on by itself." Once that server is upgraded or
stopped, the request goes on within about 90 seconds.
