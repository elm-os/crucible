#!/usr/bin/env bash
# Upgrade test, run by the compose-upgrade job of .github/workflows/docker.yml: an upgrade from the newest published
# release to the given image, as docs/self-hosting/operations.md describes it.
#
# 1. Starts compose.yaml with the release, creates the organization's owner and an API key, sends a trace, and sends
#    three MCP tool calls from two hours ago, then waits until the release reads them back. Signed in as the owner,
#    it creates a second project, sends it a trace with a key of its own, reads it back, and deletes the project as
#    docs/self-hosting/retention-and-deletion.md says.
# 2. Upgrades the stack to the given image and restarts the server twice. The first start of the new image must log
#    each migration step it adds to the ledger, and the two restarts must apply none, which the server's log shows.
# 3. Reads the trace back, and the MCP tool calls of the last seven days. A read that long takes whole hours from the
#    hourly MCP rollup, which must hold each call the release stored once: through the copy of migration step 0005
#    when the release predates it. The deleted project's list of deletion requests must show its purge, a request of
#    kind `project` that has deleted its rows, within 180 s, and ClickHouse must hold no visible span of it.
# 4. Removes step 0005 from the migrations ledger and starts the server without --migrate. It must stay not ready
#    and refuse ingest, saying to run `crucible migrate`, and turn ready once that has run.
#
#   deploy/compose/upgrade-test.sh <image> [release image] [http port] [otlp port]
#
# Like smoke-test.sh, it works in a temporary copy under its own project name and asks nothing. It reads the API's
# answers with jq, so a check holds whatever order a version writes the JSON keys in.
set -euo pipefail

command -v jq >/dev/null || { echo "the upgrade test reads JSON with jq; install jq" >&2; exit 1; }
image=${1:?usage: upgrade-test.sh <image> [release image] [http port] [otlp port]}
release=${2:-ghcr.io/elm-os/crucible:latest}
http_port=${3:-18180}
otlp_port=${4:-14418}
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
project="crucible-upgrade-$$"
overrides=(-f "$work/compose.yaml" -f "$work/compose.upgrade.yaml")

compose() {
  docker compose --project-directory "$work" "${overrides[@]}" -p "$project" "$@"
}
# shellcheck disable=SC2329 # run by the EXIT trap below
finish() {
  local status=$?
  if [ "$status" -ne 0 ]; then
    compose ps --all || true
    compose logs --no-color || true
  fi
  compose down --volumes --remove-orphans >/dev/null 2>&1 || true
  rm -rf "$work"
  exit "$status"
}
trap finish EXIT

cp "$here/compose.yaml" "$work/"
# Memory ceilings for this test only, which runs on shared machines; compose.yaml itself sets none.
cat > "$work/compose.upgrade.yaml" <<'EOF'
services:
  clickhouse:
    mem_limit: 1500m
  postgres:
    mem_limit: 768m
  crucible:
    mem_limit: 1g
EOF
# Step 4's server: the same service without --migrate.
cat > "$work/compose.no-migrate.yaml" <<'EOF'
services:
  crucible:
    command:
      - serve
      - --data-dir=/var/lib/crucible/data
EOF
cd "$work"
clickhouse_password=$(openssl rand -hex 16)
secrets=$(printf 'CLICKHOUSE_PASSWORD=%s\nPOSTGRES_PASSWORD=%s\nCRUCIBLE_MASTER_KEY=%s' "$clickhouse_password" "$(openssl rand -hex 16)" "$(openssl rand -hex 32)")
write_env() {
  printf '%s\nCRUCIBLE_IMAGE=%s\nCRUCIBLE_BIND_ADDRESS=127.0.0.1\nCRUCIBLE_HTTP_PORT=%s\nCRUCIBLE_OTLP_HTTP_PORT=%s\n' \
    "$secrets" "$1" "$http_port" "$otlp_port" > .env
}
base="http://127.0.0.1:$http_port"

# The server's log, from line $1 on.
server_log() {
  docker logs "$(compose ps --quiet crucible)" 2>&1 | tail -n "+$1"
}
log_lines() {
  docker logs "$(compose ps --quiet crucible)" 2>&1 | wc -l
}
# The rows of the project $1 in span_core that reads see, as ClickHouse's admin user counts them.
span_rows() {
  compose exec -T clickhouse clickhouse-client --user crucible_admin --password "$clickhouse_password" \
    --query "SELECT count() FROM crucible.span_core WHERE project_id = toUUID('$1')"
}
# The ClickHouse migration steps that the ledger records, one per line.
recorded_steps() {
  compose exec -T postgres psql --username=crucible --dbname=crucible --tuples-only --no-align --command \
    "SELECT id FROM schema_migrations WHERE kind <> 'postgres' ORDER BY id"
}
# Waits until /readyz answers $1 with a body that contains $2.
wait_ready() {
  local body=""
  for _ in $(seq 1 120); do
    body=$(curl --silent --write-out ' %{http_code}' "$base/readyz" || true)
    case "$body" in
      *"$2"*" $1") return 0 ;;
    esac
    sleep 1
  done
  echo "/readyz did not answer $1 with '$2' within 120 s; last answer: $body" >&2
  return 1
}
# Waits up to $3 seconds until a GET of $1, sent with the curl options that follow, answers JSON for which the jq
# filter $2 is true.
wait_for_json() {
  local url=$1 filter=$2 seconds=$3 body=""
  shift 3
  for _ in $(seq 1 "$seconds"); do
    body=$(curl --silent "$@" "$url" || true)
    # `input` fails on a body that holds no JSON value, where a bare filter would pass an empty answer.
    if jq -e -n "input | $filter" >/dev/null 2>&1 <<<"$body"; then
      return 0
    fi
    sleep 1
  done
  echo "GET $url did not answer JSON matching '$filter' within $seconds s; last response: $body" >&2
  return 1
}
# Waits until a GET of $1 with the API key $3, the first project's by default, answers JSON for which the jq filter
# $2 is true.
wait_json() {
  wait_for_json "$1" "$2" 60 --header "Authorization: Bearer ${3:-$secret}"
}
# POSTs the OTLP JSON body $1 with the API key $2, the first project's by default; prints the status.
send() {
  curl --silent --output /dev/null --write-out '%{http_code}' -X POST "http://127.0.0.1:$otlp_port/v1/traces" \
    --header "Authorization: Bearer ${2:-$secret}" --header 'Content-Type: application/json' --data "$1" || true
}
# Sends the OTLP JSON body $1 with the API key $2 until ingest takes it: a key made outside the server reaches it
# through the key feed within a few seconds (contract 11.8).
send_until_taken() {
  local status=""
  for _ in $(seq 1 20); do
    status=$(send "$1" "$2")
    [ "$status" = 200 ] && return 0
    sleep 1
  done
  echo "ingest answered $status for 20 s with a new key" >&2
  return 1
}
# Signs in as the owner, keeping the session cookie in $cookies, and sets $csrf to the session's CSRF token.
cookies="$work/cookies.txt"
sign_in() {
  csrf=$(curl --silent --cookie-jar "$cookies" -X POST "$base/api/v1/auth/login" \
    --header 'Content-Type: application/json' --header 'X-Crucible-CSRF: prelogin' --header "Origin: $base" \
    --data "$(jq -n --arg password "$owner_password" '{email: "owner@upgrade.example", password: $password}')" \
    | jq -r '.csrf_token // empty' || true)
  [ -n "$csrf" ] || { echo "signing in as the owner gave no CSRF token" >&2; return 1; }
}

echo "starting the release, $release"
write_env "$release"
compose up --detach --wait --wait-timeout 240

echo "creating the organization and its owner"
owner_password=$(openssl rand -hex 16)
printf '%s\n' "$owner_password" | compose exec -T crucible crucible admin init \
  --org-name Upgrade --email owner@upgrade.example --name Owner

echo "making an API key for the first project, default"
made=$(compose exec -T crucible crucible admin create-key --project default --note 'compose upgrade')
project_id=$(printf '%s\n' "$made" | sed -n 's/^project_id = "\(.*\)"$/\1/p')
secret=$(printf '%s\n' "$made" | sed -n 's/^secret_key = "\(.*\)"$/\1/p')
if [ -z "$project_id" ] || [ -z "$secret" ]; then
  echo "crucible admin create-key printed no key: $made" >&2
  exit 1
fi

trace_id=$(openssl rand -hex 16)
now=$(date +%s)
trace='{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"compose-upgrade"}}]},
  "scopeSpans":[{"spans":[{"traceId":"'"$trace_id"'","spanId":"'"$(openssl rand -hex 8)"'","name":"compose upgrade span",
  "kind":1,"startTimeUnixNano":"'"$now"'000000000","endTimeUnixNano":"'"$now"'250000000"}]}]}]}'
# Server-side MCP tool calls two hours ago, inside a whole hour of a seven-day window, so a seven-day read takes
# them from the hourly rollup.
called=$((now - 7200))
call() {
  printf '{"traceId":"%s","spanId":"%s","name":"tools/call upgrade_lookup","kind":2,"startTimeUnixNano":"%s000000000",
    "endTimeUnixNano":"%s010000000","attributes":[{"key":"mcp.method.name","value":{"stringValue":"tools/call"}},
    {"key":"gen_ai.tool.name","value":{"stringValue":"upgrade_lookup"}}]}' \
    "$(openssl rand -hex 16)" "$(openssl rand -hex 8)" "$called" "$called"
}
calls='{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"upgrade-mcp"}}]},
  "scopeSpans":[{"spans":['"$(call),$(call),$(call)"']}]}]}'

echo "sending trace $trace_id and three MCP tool calls"
send_until_taken "$trace" "$secret"
status=$(send "$calls")
[ "$status" = 200 ] || { echo "ingest answered $status to the MCP tool calls" >&2; exit 1; }

trace_url="$base/api/v1/projects/$project_id/traces/$trace_id"
week="$base/api/v1/projects/$project_id/mcp/tools?side=server&from=$(date -u -d "@$((now - 7 * 86400))" +%Y-%m-%dT%H:%M:%SZ)"
span='any(.spans[]?; .name == "compose upgrade span")'
three='any(.data[]?; .tool_name == "upgrade_lookup" and .stats.calls == 3)'
echo "reading them back from the release"
wait_json "$trace_url" "$span"
# The release has stored the calls in the minute rollup, so only the copy of step 0005 brings them to the hourly one.
wait_json "$week&to=$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$three"

# A project that the release deletes: a release without project deletion requests leaves its data, which the purge
# of the new image removes, and a release with them has purged it already.
echo "signing in as the owner and creating a second project, deleted"
sign_in
created=$(curl --silent --cookie "$cookies" -X POST "$base/api/v1/projects" \
  --header 'Content-Type: application/json' --header "X-Crucible-CSRF: $csrf" --header "Origin: $base" \
  --data '{"name": "Deleted", "slug": "deleted"}' || true)
deleted_id=$(jq -r '.id // empty' <<<"$created" 2>/dev/null || true)
[ -n "$deleted_id" ] || { echo "POST projects made no project: $created" >&2; exit 1; }
made=$(compose exec -T crucible crucible admin create-key --project deleted --note 'compose upgrade, deleted project')
deleted_secret=$(printf '%s\n' "$made" | sed -n 's/^secret_key = "\(.*\)"$/\1/p')
[ -n "$deleted_secret" ] || { echo "crucible admin create-key printed no key for the second project: $made" >&2; exit 1; }
deleted_trace=$(openssl rand -hex 16)
send_until_taken '{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"compose-upgrade"}}]},
  "scopeSpans":[{"spans":[{"traceId":"'"$deleted_trace"'","spanId":"'"$(openssl rand -hex 8)"'","name":"deleted project span",
  "kind":1,"startTimeUnixNano":"'"$now"'000000000","endTimeUnixNano":"'"$now"'250000000"}]}]}]}' "$deleted_secret"
wait_json "$base/api/v1/projects/$deleted_id/traces/$deleted_trace" 'any(.spans[]?; .name == "deleted project span")' \
  "$deleted_secret"
# A read can come from the server's index of recent spans: the purge must find the span in ClickHouse.
for attempt in $(seq 1 60); do
  [ "$(span_rows "$deleted_id")" -gt 0 ] && break
  if [ "$attempt" = 60 ]; then
    echo "ClickHouse holds no span of the second project after 60 s" >&2
    exit 1
  fi
  sleep 1
done
echo "deleting the second project, $deleted_id"
etag=$(curl --silent --cookie "$cookies" --dump-header - --output /dev/null "$base/api/v1/projects/$deleted_id" \
  | tr -d '\r' | grep -i '^etag:' | cut -d ' ' -f 2 || true)
[ -n "$etag" ] || { echo "GET projects/$deleted_id answered no ETag" >&2; exit 1; }
status=$(curl --silent --output /dev/null --write-out '%{http_code}' --cookie "$cookies" -X DELETE \
  "$base/api/v1/projects/$deleted_id" --header "X-Crucible-CSRF: $csrf" --header "Origin: $base" \
  --header "If-Match: $etag" || true)
[ "$status" = 204 ] || { echo "DELETE projects/$deleted_id answered $status, expected 204" >&2; exit 1; }

echo "upgrading to $image"
before=$(recorded_steps)
write_env "$image"
compose up --detach --wait --wait-timeout 240
running=$(docker inspect --format '{{.Config.Image}}' "$(compose ps --quiet crucible)")
[ "$running" = "$image" ] || { echo "after the upgrade the server runs $running, expected $image" >&2; exit 1; }
upgrade_log=$(server_log 1)
case "$upgrade_log" in
  *'ingest is open'*) ;;
  *) echo "the server's log shows no start of $image" >&2; exit 1 ;;
esac
# Read here, not inside the process substitution, whose failure set -e would not see.
after=$(recorded_steps)
for step in $(comm -13 <(printf '%s\n' "$before" | sort) <(printf '%s\n' "$after" | sort)); do
  if ! printf '%s\n' "$upgrade_log" | grep -q "migration step applied.*$step"; then
    echo "the ledger gained step $step, and the first start of $image did not log that it applied it" >&2
    exit 1
  fi
  echo "the upgrade applied step $step"
done

for restart in 1 2; do
  echo "restart $restart"
  from=$(( $(log_lines) + 1 ))
  compose restart crucible
  wait_ready 200 ready
  restart_log=$(server_log "$from")
  case "$restart_log" in
    *'ingest is open'*) ;;
    *) echo "restart $restart: the server's log shows no start" >&2; exit 1 ;;
  esac
  if applied=$(printf '%s\n' "$restart_log" | grep -E 'migration step applied|with other content'); then
    echo "restart $restart applied migration steps again:" >&2
    echo "$applied" >&2
    exit 1
  fi
done
echo "ok: the restarts applied no migration step"

wait_json "$trace_url" "$span"
echo "ok: the trace came back"
wait_json "$week&to=$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$three"
echo "ok: a seven-day MCP read counts each call once"

# Its deletes have run by `applied`; removal from storage waits for the mask cycle, 6 h.
echo "waiting for the purge of the project the release deleted"
sign_in
purged='any(.data[]?; .kind == "project" and (.state == "applied" or .state == "verified" or .state == "completed"))'
wait_for_json "$base/api/v1/projects/$deleted_id/deletion-requests" "$purged" 180 --cookie "$cookies"
left=$(span_rows "$deleted_id")
[ "$left" = 0 ] || { echo "ClickHouse still holds $left visible span_core rows of the deleted project" >&2; exit 1; }
echo "ok: the project the release deleted is purged"

echo "starting the server without --migrate on a ledger that lacks step 0005"
compose exec -T postgres psql --username=crucible --dbname=crucible --quiet --command \
  "DELETE FROM schema_migrations WHERE id = '0005_mcp_tool_rollup_hourly'"
overrides+=(-f "$work/compose.no-migrate.yaml")
compose up --detach crucible
# shellcheck disable=SC2016 # the backticks are part of the server's message
wait_ready 503 'run `crucible migrate`'
status=$(send "$trace")
[ "$status" = 503 ] || { echo "ingest answered $status before step 0005 was recorded, expected 503" >&2; exit 1; }
compose exec -T crucible crucible migrate
wait_ready 200 ready
echo "ok: without --migrate the server waited for step 0005 and opened once crucible migrate had run"
