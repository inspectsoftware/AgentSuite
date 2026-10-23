#!/usr/bin/env bash
# The AgentSuite REST API (/v1) end to end with curl: open a session, remember, search, link,
# write and read a file with If-Match, create, claim and finish a task, read the timeline, tail
# live events, end the session. Needs a running agentsuited and curl (no jq).
#
#   AGENTSUITE_URL    default: http://<daemon.addr> of the data folder ($AGENTSUITE_HOME, else
#                     %APPDATA%/AgentSuite or ~/.agentsuite)
#   AGENTSUITE_TOKEN  default: that folder's daemon.token; an agent token or API key works too
#                     (it needs brain:read, brain:write and files:<project>)
#   PROJECT           default: curl-demo
#
# Every request is printed with its status and the start of its reply; the script stops at the
# first unexpected status. The OpenAPI description is at $AGENTSUITE_URL/v1/openapi.json and
# interactive docs at $AGENTSUITE_URL/docs.
set -euo pipefail

home="${AGENTSUITE_HOME:-}"
if [ -z "$home" ]; then
  if [ -n "${APPDATA:-}" ]; then home="$APPDATA/AgentSuite"; else home="$HOME/.agentsuite"; fi
fi
url="${AGENTSUITE_URL:-}"
[ -n "$url" ] || url="http://$(cat "$home/daemon.addr" 2>/dev/null)" || true
[ "$url" != "http://" ] || { echo "no daemon.addr in $home: start agentsuited, or set AGENTSUITE_URL" >&2; exit 1; }
token="${AGENTSUITE_TOKEN:-$(cat "$home/daemon.token" 2>/dev/null || true)}"
[ -n "$token" ] || { echo "no token: set AGENTSUITE_TOKEN or AGENTSUITE_HOME" >&2; exit 1; }
project="${PROJECT:-curl-demo}"
session=""
headers="$(mktemp)"
events="$(mktemp)"
# The bearer reaches curl in a file (mktemp: mode 600), never as an argument: other users can
# read a process's arguments (ps, /proc/<pid>/cmdline).
auth="$(mktemp)"
trap 'rm -f "$headers" "$events" "$auth"; [ -z "${tail_pid:-}" ] || kill "$tail_pid" 2>/dev/null || true' EXIT
printf 'Authorization: Bearer %s\n' "$token" >"$auth"

step() { printf '\n== %s\n' "$*"; }

# send METHOD PATH [JSON] [curl args...]: sets $status and $reply, prints both (reply cut).
send() {
  local method=$1 path=$2 body=${3:-}
  shift $(($# < 3 ? $# : 3))
  local args=(-sS -X "$method" -H @"$auth" -D "$headers" -w $'\n%{http_code}')
  [ -z "$session" ] || args+=(-H "AgentSuite-Session: $session")
  [ -z "$body" ] || args+=(-H "Content-Type: application/json" --data-binary "$body")
  local out
  out=$(curl "${args[@]}" "$@" "$url$path")
  status=${out##*$'\n'}
  reply=${out%$'\n'*}
  printf '%s %s -> %s\n  %s\n' "$method" "$path" "$status" "$(printf '%s' "$reply" | head -c 400 | tr '\n' ' ')"
}

# expect CODES...: stops unless the last status is one of them.
expect() {
  for c in "$@"; do [ "$status" = "$c" ] && return 0; done
  echo "expected HTTP $*, got $status" >&2
  exit 1
}

# field NAME: string field NAME of the last reply (compact JSON; the last one if it repeats).
field() { printf '%s' "$reply" | sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p"; }

step "Open a session (its id goes in the AgentSuite-Session header from now on)"
# An agent token or API key can only be its own agent, so the daemon fills in agent_name.
agent='"agent_name":"curl-demo",'
case "$token" in as_agt_* | as_key_*) agent="" ;; esac
send POST /v1/sessions "{$agent\"model\":\"curl\",\"purpose\":\"REST demo\",\"project\":\"$project\"}"
expect 201
session=$(field session)
echo "  session $session"

step "Remember a fact (a rerun merges into the same memory: 200 instead of 201)"
send POST /v1/memories '{"text":"The curl demo service listens on port 8080","tags":["demo"]}'
expect 201 200

step "Search"
send GET "/v1/brain/search?query=demo%20port&limit=3"
expect 200

step "Link: an entity, then a link from the project to it"
send POST /v1/entities '{"name":"demo-db","kind":"tool","summary":"The demo database"}'
expect 201 200
send POST /v1/links "{\"from\":\"$project\",\"to\":\"demo-db\",\"rel\":\"depends_on\"}"
expect 201 200

step "Files: create (201), read (ETag), replace with If-Match, then a stale If-Match is a 409"
file="notes/plan-$(date +%s)-$$.md"
send PUT "/v1/files/$project/$file" "" -H "Content-Type: text/markdown" --data-binary $'# Plan\n- ship v1\n'
if [ "$status" = 403 ]; then
  # The agent lacks files:<project>, so an approval waits for the human. With daemon.token this
  # script is the human's own program and approves it, as the AgentSuite app would.
  approval=$(printf '%s' "$reply" | sed -n 's/.*Approval \(a[0-9]*\) waits.*/\1/p')
  [ -n "$approval" ] || exit 1
  send POST "/api/approvals/$approval/approve"
  expect 200
  send PUT "/v1/files/$project/$file" "" -H "Content-Type: text/markdown" --data-binary $'# Plan\n- ship v1\n'
fi
expect 201
send GET "/v1/files/$project/$file"
expect 200
etag=$(field etag)
send PUT "/v1/files/$project/$file" "" -H "Content-Type: text/markdown" -H "If-Match: \"$etag\"" --data-binary $'# Plan\n- ship v1\n- write the docs\n'
expect 200
send PUT "/v1/files/$project/$file" "" -H "Content-Type: text/markdown" -H "If-Match: \"$etag\"" --data-binary $'# Plan\n- lost update\n'
expect 409
echo "  the problem's fix: $(field fix)"

step "Tail live events (task.* of $project) while the task steps run"
# In the session, so an agent token or API key does not open an implicit one for the stream.
curl -sSN -H @"$auth" -H "AgentSuite-Session: $session" "$url/v1/events?types=task.created,task.claimed,task.changed&project=$project" >"$events" &
tail_pid=$!
sleep 1

step "Tasks: create, claim, finish"
send POST /v1/tasks '{"title":"Ship the curl demo","priority":2}'
expect 201
task=$(field id)
send POST "/v1/tasks/$task/claim" '{"minutes":30}'
expect 200
send PATCH "/v1/tasks/$task" '{"status":"done"}'
expect 200

step "Timeline (newest first)"
send GET "/v1/timeline?limit=5"
expect 200

step "Events seen by the tail"
sleep 1
kill "$tail_pid" 2>/dev/null || true
wait "$tail_pid" 2>/dev/null || true
tail_pid=""
grep '^event:' "$events" | sed 's/^/  /' || true
grep -q '^event: task.changed' "$events" || { echo "no task.changed event arrived" >&2; exit 1; }

step "End the session (learned becomes a memory, next an open task)"
send POST "/v1/sessions/$session/end" '{"summary":"Ran the curl demo","learned":["The /v1 API mirrors the MCP tools"],"next":["Try the interactive docs at /docs"]}'
expect 200

printf '\ncurl demo done: every step answered as expected.\n'
