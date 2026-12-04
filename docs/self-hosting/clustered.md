# Clustered ClickHouse

Crucible stores its telemetry on a self-hosted ClickHouse cluster of one shard with two or more replicas,
coordinated by ClickHouse Keeper. Every replica holds a copy of every table, and inserts continue while a majority
of the replicas is up, with the limits in [failure behaviour](#failure-behaviour). It needs Crucible 0.1.3 or newer;
ClickHouse Cloud is refused at startup.

## How it works

```mermaid
flowchart LR
    crucible["Crucible"] -->|"inserts, reads, deletes"| r1["Replica 1"]
    r1 <-->|"each replica copies the others' inserts"| r2["Replica 2"]
    r1 --- keeper["ClickHouse Keeper"]
    r2 --- keeper
```

1. Crucible talks to one replica, the one `clickhouse.url` names. `clickhouse.cluster` names the cluster that holds
   it in the servers' `remote_servers` configuration.
2. On its first start Crucible creates its databases, tables, users and row policies on every replica, with
   `ON CLUSTER` statements. Its tables are replicated tables (`ReplicatedMergeTree` and
   `ReplicatedAggregatingMergeTree`), so every insert and every delete reaches every replica through Keeper.
3. An insert counts as stored once a majority of the replicas holds it: both of two replicas, any two of three. The
   insert carries a deduplication token that Keeper keeps for every replica, so an insert sent again through any
   replica after a lost answer is stored once.
4. When the answer to an insert is lost, Crucible asks every replica whether the insert landed before it sends it
   again. The insert is stored once a majority holds it, and missing once every replica has answered without it; in
   between Crucible asks again. So while a replica is down, an insert whose answer was lost waits until that
   replica answers.
5. Retention and deletion requests send their deletes to the replica Crucible talks to, and replication runs them on
   every replica. A deletion request is `applied` once every replica has run its deletes, and `verified` once no
   replica returns a deleted row or holds a part that still carries deleted rows.

## Run it with Docker Compose

`deploy/compose/compose.cluster.yaml` runs two ClickHouse 26.8 replicas and one ClickHouse Keeper beside Crucible and
Postgres 18. The file holds the ClickHouse and Keeper configuration itself, so it is the only file you need. It
needs Docker Compose 2.23.1 or newer, the first version that reads configuration files written inside the Compose
file, and step 2 needs `openssl` and a POSIX shell.

1. Download the Compose file into a new folder, and work in that folder:

   ```sh
   mkdir crucible-cluster && cd crucible-cluster
   curl -fsSLO https://raw.githubusercontent.com/elm-os/crucible/v0.1.4/deploy/compose/compose.cluster.yaml
   ```

2. Make the `.env` file beside it, once. The last line pins the image of the release the Compose file comes from:

   ```sh
   printf 'CLICKHOUSE_PASSWORD=%s\nCLICKHOUSE_CLUSTER_SECRET=%s\nPOSTGRES_PASSWORD=%s\nCRUCIBLE_MASTER_KEY=%s\n' \
     "$(openssl rand -hex 16)" "$(openssl rand -hex 16)" "$(openssl rand -hex 16)" "$(openssl rand -hex 32)" > .env
   echo 'CRUCIBLE_IMAGE=ghcr.io/elm-os/crucible:0.1.4' >> .env
   ```

3. Start it:

   ```sh
   docker compose -f compose.cluster.yaml up -d --wait
   ```

4. Create the organization and its owner as in the
   [quickstart](quickstart.md#3-create-the-organization-and-its-owner). The setup link is in the logs:

   ```sh
   docker compose -f compose.cluster.yaml logs crucible | grep 'setup/?token='
   ```

   Or, without a browser: `crucible admin init` reads the password from the first line of standard input. In a
   script, pipe it in and add `-T`, so that `docker compose exec` passes the pipe on instead of opening a terminal:

   ```sh
   printf '%s\n' "$OWNER_PASSWORD" | docker compose -f compose.cluster.yaml exec -T crucible \
     crucible admin init --org-name Acme --email you@example.com --name 'Your Name'
   ```

The folder holds no `compose.yaml`, so every `docker compose` command of the quickstart needs `-f compose.cluster.yaml`
here; without it, Compose answers `no configuration file provided`. For example, an API key and a password-reset
link:

```sh
docker compose -f compose.cluster.yaml exec crucible crucible admin create-key --project default
docker compose -f compose.cluster.yaml exec crucible crucible admin reset-password you@example.com
```

And to stop it:

```sh
docker compose -f compose.cluster.yaml down        # keeps the data
docker compose -f compose.cluster.yaml down -v     # removes it
```

Optional settings, in `.env`:

| Setting | Default | Meaning |
|---|---|---|
| `CRUCIBLE_IMAGE` | `ghcr.io/elm-os/crucible:latest` | The Crucible image, such as `ghcr.io/elm-os/crucible:0.1` for a release line or `crucible:dev` for an image you built |
| `CRUCIBLE_BIND_ADDRESS` | `0.0.0.0` | The host address the ports are published on |
| `CRUCIBLE_HTTP_PORT` | `8080` | The host port of the main listener: the UI, the REST API, the MCP server and OTLP/HTTP ingest |
| `CRUCIBLE_OTLP_HTTP_PORT` | `4318` | The host port of OTLP/HTTP ingest |

The ports are published on every interface, so other machines on your network can send traces and sign in. Add
`CRUCIBLE_BIND_ADDRESS=127.0.0.1` to `.env` to keep them on this machine.

The file names its Compose project `crucible-cluster`, so a second copy on the same machine would share the first
one's containers and volumes. Give a second copy its own project name, with `-p <name>` on every command or
`COMPOSE_PROJECT_NAME=<name>` in its `.env`, and its own `CRUCIBLE_HTTP_PORT` and `CRUCIBLE_OTLP_HTTP_PORT`.

The file runs these services:

- `keeper`: one ClickHouse Keeper, with its log and snapshots in the volume `keeper-data`;
- `clickhouse-1` and `clickhouse-2`: the replicas, each with its own volume, in the cluster `crucible`. Both define
  the cluster with the shared secret `CLICKHOUSE_CLUSTER_SECRET`, Keeper, the macros `shard` and `replica`, and
  `distributed_ddl_use_initial_user_and_roles`;
- `postgres`: the control plane and the migrations ledger;
- `crucible`: the server, with `CRUCIBLE_CLICKHOUSE_URL=http://clickhouse-1:8123` and
  `CRUCIBLE_CLICKHOUSE_CLUSTER=crucible`, started with `--migrate`;
- `ready`: reports Crucible's `/readyz` as its health, as in `compose.yaml`.

With two replicas an insert needs both, so while one is down ClickHouse refuses inserts and Crucible keeps what it
acknowledged in its write-ahead log until the replica is back. With three replicas, inserts continue while one is
down. To run three, add a `clickhouse-3` service and a third `<replica>` to the cluster definition in the file, before
the first start, or later and then restart `crucible`: it starts with `--migrate`, which creates Crucible's tables,
users and row policies on a replica that lacks them ([adding a replica](#adding-a-replica)).

## Point Crucible at a cluster you run

1. Set up the replicas, each as the list below says. A replica added later gets Crucible's tables, users and row
   policies from `crucible migrate` or a start with `--migrate` ([adding a replica](#adding-a-replica)).
2. Set `clickhouse.url` and `clickhouse.cluster`, as the table below says, and give the deployment a Postgres
   database of its own. The migrations ledger in the database of a deployment on another ClickHouse, such as a
   single-server one, records steps that created service users the cluster does not hold, and Crucible refuses it
   and names the fix ([troubleshooting](troubleshooting.md#the-server-is-not-ready)).
3. Start Crucible once with `--migrate`, or run `crucible migrate`. It checks the cluster first and, when something is
   missing, refuses with a message that names what to change; otherwise it creates its databases, tables, users and
   row policies on every replica.

The two settings ([configuration](configuration.md#clickhouse)):

| Setting | Value |
|---|---|
| `clickhouse.url` (`CRUCIBLE_CLICKHOUSE_URL`, `--clickhouse-url`) | The HTTP endpoint of one replica, for example `http://clickhouse-1.internal:8123` |
| `clickhouse.cluster` (`CRUCIBLE_CLICKHOUSE_CLUSTER`, `--clickhouse-cluster`) | The cluster's name in `remote_servers` |

The cluster needs the following. Before any statement runs on the cluster, Crucible checks the shard, the secret,
Keeper, the macros and the server setting on the replica it talks to, and the tables on every replica that answers,
and refuses to start with a message that names what to change. It checks the version and the settings once it has
migrated, as on a single server. A replica without the admin user fails the first `ON CLUSTER` statement with that
replica's error. At every start and migration Crucible also reads what each replica holds: its tables, service
users and row policies, the SQL workspace's role, views and probe users, and the `replica` macro. It warns about a
replica that lacks any of them and creates them when it migrates ([adding a replica](#adding-a-replica)); a start
without `--migrate` through such a replica stays not ready.

- **One shard.** The named cluster has one shard with two or more replicas. A cluster of several shards is refused.
- **A cluster secret.** The cluster's entry in `remote_servers` holds a `<secret>` on every replica, so a query that
  one replica sends to another runs as the user who sent it. Without it, that query runs as the user that
  `remote_servers` names, whose grants and row policies are not Crucible's.
- **Keeper.** Every replica has a `<zookeeper>` section that reaches ClickHouse Keeper.
- **The macros `shard` and `replica`** on every replica. Crucible's replication path is
  `/clickhouse/tables/{shard}/{database}/{table}` and its replica name `{replica}`.
- **`distributed_ddl_use_initial_user_and_roles` set to 1** on every replica. The `ON CLUSTER` statements that
  create the text indexes need it.
- **The admin user on every replica**, with the same password, access management and all privileges, as the user
  that the official image creates with `CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1`
  ([your own ClickHouse](README.md#your-own-clickhouse-and-postgres)). Crucible creates its service users and the
  SQL workspace's users on every replica with it, and runs its checks of the cluster as it: they read
  `system.clusters`, `system.macros` and `system.zookeeper`, and send statements to every replica.
- **No single-server tables.** The database `crucible` is empty or absent on every replica: Crucible creates its
  tables. Tables that are not replicated, such as those of a single-server deployment, are refused on any replica,
  and the refusal names the replica and its tables. Crucible does not convert them, and its `ON CLUSTER` statements
  would leave them as they are on that replica. Put an empty replica in its place, or drop the database on it
  (`DROP DATABASE crucible SYNC`, which deletes its rows).
- **ClickHouse 26.3 or newer**, with the settings Crucible sends, as on a single server.

A `remote_servers` entry with all of this, on every replica:

```xml
<clickhouse>
  <remote_servers>
    <crucible>
      <secret from_env="CLICKHOUSE_CLUSTER_SECRET"/>
      <shard>
        <internal_replication>true</internal_replication>
        <replica><host>clickhouse-1.internal</host><port>9000</port></replica>
        <replica><host>clickhouse-2.internal</host><port>9000</port></replica>
        <replica><host>clickhouse-3.internal</host><port>9000</port></replica>
      </shard>
    </crucible>
  </remote_servers>
  <zookeeper>
    <node><host>keeper-1.internal</host><port>9181</port></node>
    <node><host>keeper-2.internal</host><port>9181</port></node>
    <node><host>keeper-3.internal</host><port>9181</port></node>
  </zookeeper>
  <macros>
    <shard>01</shard>
    <replica>clickhouse-1.internal</replica>
  </macros>
  <distributed_ddl_use_initial_user_and_roles>1</distributed_ddl_use_initial_user_and_roles>
</clickhouse>
```

Each replica names itself in `<replica>` under `<macros>`.

### One address, not a list

Crucible reaches the cluster through the one address in `clickhouse.url`. The insert protocol holds whichever replica
answers there: an insert sent again is checked against the tokens that Keeper keeps for every replica, and the
question whether a lost insert landed goes to every replica. A list of replicas in Crucible would add nothing to that.

The address can be one replica, or a balancer that sends every connection to one replica while it is up and moves to
another only when that one is down (active and backup). Do not spread Crucible's connections over the replicas: a
delete is followed by a read of the work it started, and a replica that lags behind may not list that work yet.

## What Keeper needs

- Keeper holds each table's replication log, the parts each replica holds, and the deduplication tokens of the last
  20,000 inserts into each table, for at most 2 hours.
- While no replica reaches Keeper, the replicated tables are read-only: reads work, inserts are refused, and Crucible
  keeps what it acknowledged in its write-ahead log and sends it again once Keeper answers.
- Three Keeper servers keep the cluster writable while one of them is down; the Compose file runs one.
- Keep Keeper's volume with the replicas' volumes: the replicas cannot accept inserts without the state it holds.

## Failure behaviour

| What fails | What happens |
|---|---|
| One of three replicas | Inserts land on the other two. Reads and the API work while the replica Crucible talks to is up. An insert whose outcome was unknown and that never landed, such as one that timed out before ClickHouse wrote it or a batch still in the write-ahead log when Crucible restarts, waits in the log until the replica is back: only then can every replica answer that it is missing. A deletion request reaches `applied` once the replica is back and has run its deletes; a retention partition drop is sent again until every replica has run it |
| One of two replicas | An insert needs both replicas, so ClickHouse refuses it (`TOO_FEW_LIVE_REPLICAS`). Ingest continues into the write-ahead log, which is shipped once the replica is back. A server that starts meanwhile stays not ready, with the reason |
| A replica, in the middle of an insert | The insert's outcome is unknown. Crucible sends it again only after every replica has answered without it, and counts it stored once a majority holds it |
| The replica that `clickhouse.url` names | Crucible cannot reach ClickHouse, as with a single server that is down: ingest continues into the write-ahead log, the trace list and trace detail answer from memory and say the answer is partial, and other reads answer `telemetry_store_unavailable`. A balancer that fails over to another replica keeps Crucible connected |
| Keeper | The replicated tables are read-only: reads work, and inserts wait in the write-ahead log |
| A replica that lacks Crucible's tables, users or row policies, such as one added later or rebuilt empty | Every start and migration warns and names it. `crucible migrate`, or a start with `--migrate`, creates them, and replication brings the rows ([adding a replica](#adding-a-replica)). A start without `--migrate` through that replica stays not ready |
| A replica, while a migration step applies | The step fails and the ledger does not record it. `crucible migrate` exits with 1, and a server started with `--migrate` stays not ready; both name the replica, for example `clickhouse-2:9000 in cluster crucible did not answer, and every replica runs the ON CLUSTER statements: start it, then migrate again` |

The write-ahead log grows while inserts wait. When it reaches its high-water mark, or the disk is nearly full, ingest
answers 503 with `Retry-After` ([operations](operations.md#memory-and-disk)).

## Reads while a replica lags

Crucible reads from the replica it talks to. An insert lands on that replica first and counts as stored once a
majority holds it, so reads through one replica, or through a balancer that keeps to one replica, return every
acknowledged row.

After a balancer moves to another replica, a read can miss rows stored in the last moments until that replica has
fetched them. This happens only when the new replica was outside an insert's majority, which needs three replicas or
more: with two, every stored insert is on both. On the server that received a trace, the trace stays readable from
memory for 10 seconds after ClickHouse holds it, which covers the usual replication delay.

No ClickHouse setting closes this gap. `select_sequential_consistency` works only while quorum inserts run one at a
time (`insert_quorum_parallel = 0`), and Crucible runs several inserts into one table at once.

## Adding a replica

A replica added to the cluster in `remote_servers` after the first migration, or one rebuilt from an empty disk, also
under its old replica name, lacks Crucible's databases, tables, users, roles, row policies and views. With
`clickhouse.cluster` set, `crucible migrate` and a start with `--migrate` create them on it while another replica holds
all of them. No data statement runs: the rows reach the replica by replication, and the migrations ledger does not
change.

1. Set the replica up as [the list above](#point-crucible-at-a-cluster-you-run) says, and add it to the cluster's entry
   in `remote_servers` on every replica. ClickHouse reads a changed `remote_servers` without a restart.
2. Run `crucible migrate`, or start one server with `--migrate`, with the master key that the deployment was migrated
   with. The log says `created Crucible's tables, users and row policies on a replica that lacked them; it fetches the
   existing rows from the other replicas`, with the replica in `replica`.

The repair needs:

- **A ledger of this version.** With Postgres, the migrations ledger records every ClickHouse step of this version with
  its current content. Otherwise the migration refuses before it changes anything, so add a replica only once the
  version's migration has applied.
- **Every replica, to repair another.** For a replica other than the one `clickhouse.url` names, the statements run
  `ON CLUSTER`, so every replica has to answer. While one does not, `crucible migrate` exits with 1 and names both
  replicas, and a start with `--migrate` logs at warn `replicas in the cluster lack Crucible's tables, users or row
  policies, and creating them waits; the start goes on without them` and goes on with its start.
- **One replica, to repair itself.** When `clickhouse.url` names the replica that lacks the objects, the statements run
  on that replica only, and no other replica has to answer except one that holds the service users: from the replica,
  `crucible_maint` signs in to it over the replicas' native port, which they already reach for replication, to check the
  master key. That replica's `query_log` shows the password as `[HIDDEN]`.
- **The master key** that the deployment was migrated with. Under another key, nothing is created.

A replica rebuilt under its old name leaves the registrations of its old tables in Keeper, which the repair drops first,
logging `dropped the registration that a replica rebuilt under the same name left in Keeper, so it can create the table
again` with `replica` and `table`. When the old server crashed rather than shut down, Keeper keeps those registrations
running until its session times out (30 seconds by default), and the repair waits up to 60 seconds for that.

Until the repair has run, every start and migration warns, naming each replica and what it lacks, and a start without
`--migrate` through a replica that lacks the objects stays not ready
([troubleshooting](troubleshooting.md#the-server-is-not-ready)). Its startup check inserts with a majority quorum, so
with three replicas, one down and one that lacks the tables, it stays not ready (`TOO_FEW_LIVE_REPLICAS`) and retries;
each retry migrates again, so once the replica that was down answers, the next retry repairs the other one.

The repair also creates the SQL workspace's role, profile, quota, views and probe users on the replica. Each project's
own workspace users reach it within an hour, when Crucible next confirms them.

## Upgrades

- Upgrade ClickHouse one replica at a time. Wait until each replica is healthy and has caught up
  (`SELECT max(absolute_delay) FROM system.replicas` answers 0) before the next. With two replicas, inserts wait in
  the write-ahead log while one restarts.
- A Crucible version that adds a migration step applies it `ON CLUSTER`, so every replica must be up. A start with a
  replica down stays not ready, names the replica, and applies the step once the replica answers.
- With Postgres, add a replica only once the version's migration has applied. A replica that lacks Crucible's
  objects while a step of this version is still to apply is refused before anything changes: the message says to
  remove the replica from `remote_servers` on every replica, migrate, then add the replica back and migrate again.
- Without Postgres there is no migrations ledger, so `--migrate` applies every step at each start, and each start
  needs every replica. Each start first creates what a replica lacks, and runs a step's data statements only after
  the replica that `clickhouse.url` names has fetched the tables they read.
- The rest of [operations](operations.md#upgrades) applies as on a single server: keep the master key, and take a
  backup before an upgrade.
