#!/usr/bin/env bash
# Verifies the daemon-wide sandbox limits against a real daemon: max_sandboxes
# (429, the counter, the cap holding under concurrent creates, resume and fork
# counting against it) and max_sandbox_lifetime_secs (the default, the ceiling
# on a request's own value, expiry and its history reason).
#
# The limits are startup configuration, so this restarts the daemon with them
# set (and the default warm pool off, whose background boots would take slots),
# then restarts it again without at the end. It is therefore not part of
# integration-test.sh, whose topics share one long-running daemon.
# Per-sandbox lifetimes that need no daemon setting are the integration topic
# 36-sandbox-lifetime.sh.
#
# Usage: scripts/limits-test.sh [base-url]
set -uo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BASE="${1:-http://127.0.0.1:7777}"
CTL="$SCRIPT_DIR/sandkilnd-ctl.sh"
FAIL=0
ok()  { echo "  ok   - $1"; }
bad() { echo "  FAIL - $1"; FAIL=$((FAIL + 1)); }
json() { python3 -c "import sys,json;d=json.load(sys.stdin);print($1)"; }
AUTH=()
[ -n "${SANDKILN_AUTH_TOKEN:-}" ] && AUTH=(-H "Authorization: Bearer $SANDKILN_AUTH_TOKEN")
api() { curl -s "${AUTH[@]}" "$@"; }
code_of() { curl -s -o "$WORK/last.json" -w '%{http_code}' "${AUTH[@]}" "$@"; }
WORK="$(mktemp -d)"
CREATED=()
SNAPSHOTS=()
cleanup() {
  for id in "${CREATED[@]}"; do api -X DELETE "$BASE/sandboxes/$id?keep=false" -o /dev/null; done
  for id in "${SNAPSHOTS[@]}"; do api -X DELETE "$BASE/snapshots/$id" -o /dev/null; done
  rm -rf "$WORK"
  "$CTL" restart --no-build >/dev/null 2>&1 || echo "WARNING: could not restart the daemon with its normal configuration"
}
trap cleanup EXIT
# Sets CREATED_ID (empty on failure) and LAST_STATUS. Called without a command
# substitution so the status survives for the caller to check.
create() {
  LAST_STATUS="$(code_of -X POST "$BASE/sandboxes" -H 'content-type: application/json' -d "$1")"
  CREATED_ID=""
  [ "$LAST_STATUS" = 200 ] && CREATED_ID="$(python3 -c "import json;print(json.load(open('$WORK/last.json'))['id'])")"
}
IMAGE_JSON=""
[ -n "${SANDKILN_INTEGRATION_TEST_IMAGE:-}" ] && IMAGE_JSON="\"image_id\":\"$SANDKILN_INTEGRATION_TEST_IMAGE\""
"$CTL" status >/dev/null 2>&1 || { echo "daemon not running: start it first (scripts/sandkilnd-ctl.sh start)"; exit 2; }

echo "=== max_sandboxes ==="
SANDKILN_MAX_SANDBOXES=2 SANDKILN_MAX_SANDBOX_LIFETIME_SECS=20 SANDKILN_DEFAULT_WARM_COUNT=0 \
  "$CTL" restart --no-build >/dev/null 2>&1 || { bad "daemon failed to restart with limits"; exit 1; }

limits="$(api "$BASE/status" | json 'str(d["limits"]["max_sandboxes"])+" "+str(d["limits"]["max_sandbox_lifetime_secs"])')"
[ "$limits" = "2 20" ] && ok "GET /status reports the limits (max_sandboxes 2, lifetime 20s)" || bad "status limits were '$limits'"

create "{$IMAGE_JSON}"; A="$CREATED_ID"; create "{$IMAGE_JSON}"; B="$CREATED_ID"
CREATED+=("$A" "$B")
[ -n "$A" ] && [ -n "$B" ] && ok "two sandboxes fit under max_sandboxes = 2" || bad "could not create two sandboxes (last status $LAST_STATUS)"

create "{$IMAGE_JSON}"; C="$CREATED_ID"
msg="$(cat "$WORK/last.json")"
if [ "$LAST_STATUS" = 429 ] && case "$msg" in *"sandbox limit reached"*"max_sandboxes = 2"*) true ;; *) false ;; esac; then
  ok "a third create is refused with 429 and a message naming the limit"
else
  bad "expected 429 naming max_sandboxes, got $LAST_STATUS: $msg"
  [ -n "$C" ] && CREATED+=("$C")
fi
rejected="$(api "$BASE/metrics" | awk '/^sandbox_limit_rejections_total /{print $2}')"
[ "${rejected:-0}" -ge 1 ] && ok "sandbox_limit_rejections_total counted it ($rejected)" || bad "sandbox_limit_rejections_total is '$rejected'"

# One free slot, five concurrent creates: exactly one may win.
api -X DELETE "$BASE/sandboxes/$A?keep=false" -o /dev/null
CREATED=("$B")
for i in 1 2 3 4 5; do
  ( curl -s -o "$WORK/race-$i.json" -w '%{http_code}\n' "${AUTH[@]}" -X POST "$BASE/sandboxes" -H 'content-type: application/json' -d "{$IMAGE_JSON}" > "$WORK/race-$i.code" ) &
done
wait
wins=0; refused=0
for i in 1 2 3 4 5; do
  case "$(cat "$WORK/race-$i.code")" in
    200) wins=$((wins + 1)); CREATED+=("$(python3 -c "import json;print(json.load(open('$WORK/race-$i.json'))['id'])")") ;;
    429) refused=$((refused + 1)) ;;
  esac
done
[ "$wins" -eq 1 ] && [ "$refused" -eq 4 ] && ok "five concurrent creates into one free slot: 1 admitted, 4 refused with 429" || bad "concurrent creates: $wins admitted, $refused refused (expected 1 and 4)"

# A held snapshot does not count; resuming and forking it does.
# Two sandboxes are running (B and the race winner). Snapshot B to free a slot.
snap="$(api -X DELETE "$BASE/sandboxes/$B" | json 'd.get("snapshot_id","")')"
[ -n "$snap" ] && SNAPSHOTS+=("$snap") && CREATED=("${CREATED[@]/$B}") && ok "stopping a sandbox keeps a snapshot (it does not count against the limit)" || bad "no snapshot from stopping B"
create "{$IMAGE_JSON}"; fill="$CREATED_ID"; [ -n "$fill" ] && CREATED+=("$fill")
[ "$LAST_STATUS" = 200 ] && ok "the freed slot can be used" || bad "create after freeing a slot: $LAST_STATUS"

[ "$(code_of -X POST "$BASE/snapshots/$snap/resume")" = 429 ] && ok "resuming a snapshot at the limit is refused with 429" || bad "resume at the limit: $(cat "$WORK/last.json")"
[ "$(code_of -X POST "$BASE/snapshots/$snap/fork")" = 429 ] && ok "forking a snapshot at the limit is refused with 429" || bad "fork at the limit: $(cat "$WORK/last.json")"
held="$(api "$BASE/snapshots" | json "1 if any(s['id']=='$snap' for s in d['snapshots']) else 0")"
[ "$held" = 1 ] && ok "the refused snapshot is still held, not consumed" || bad "the refused snapshot is gone"

echo; echo "=== max_sandbox_lifetime_secs ==="
for id in "${CREATED[@]}"; do api -X DELETE "$BASE/sandboxes/$id?keep=false" -o /dev/null; done
CREATED=()

[ "$(code_of -X POST "$BASE/sandboxes" -H 'content-type: application/json' -d "{${IMAGE_JSON:+$IMAGE_JSON,}\"max_lifetime_secs\":3600}")" = 400 ] \
  && case "$(cat "$WORK/last.json")" in *"exceeds the configured maximum of 20"*) true ;; *) false ;; esac \
  && ok "a request longer than the ceiling is a 400 naming it" || bad "a lifetime above the ceiling: $(cat "$WORK/last.json")"

create "{${IMAGE_JSON:+$IMAGE_JSON,}\"max_lifetime_secs\":4}"; short="$CREATED_ID"; [ -n "$short" ] && CREATED+=("$short")
create "{$IMAGE_JSON}"; dflt="$CREATED_ID"; [ -n "$dflt" ] && CREATED+=("$dflt")
[ -n "$short" ] && [ -n "$dflt" ] && ok "created one sandbox asking for 4s and one with the 20s default" || bad "lifetime creates failed"

alive_after() { # alive_after <id> <seconds>: waits that long, prints 1 if the sandbox still answers
  sleep "$2"
  [ "$(code_of -X POST "$BASE/sandboxes/$1/exec" -H 'content-type: application/json' -d '{"command":"true"}')" = 200 ] && echo 1 || echo 0
}
[ "$(alive_after "$short" 9)" = 0 ] && ok "the 4s sandbox was destroyed" || bad "the 4s sandbox is still alive after 9s"
[ "$(code_of -X POST "$BASE/sandboxes/$dflt/exec" -H 'content-type: application/json' -d '{"command":"true"}')" = 200 ] \
  && ok "the default-lifetime sandbox is still alive at 9s" || bad "the default-lifetime sandbox died early"
[ "$(alive_after "$dflt" 16)" = 0 ] && ok "the default-lifetime sandbox was destroyed after about 20s" || bad "the default-lifetime sandbox is still alive after 25s"

reasons="$(api "$BASE/sandboxes/history?limit=1000" | json "','.join(sorted(r.get('end_reason') or '' for r in d['history'] if r['id'] in ('$short','$dflt')))")"
[ "$reasons" = "lifetime_exceeded,lifetime_exceeded" ] && ok "both history rows ended as lifetime_exceeded" || bad "history end reasons: $reasons"
expired="$(api "$BASE/metrics" | awk '/^sandbox_lifetime_expirations_total /{print $2}')"
[ "${expired:-0}" -ge 2 ] && ok "sandbox_lifetime_expirations_total counted them ($expired)" || bad "sandbox_lifetime_expirations_total is '$expired'"
CREATED=()

echo; [ "$FAIL" -eq 0 ] && echo "limits test: passed" || echo "limits test: $FAIL failed"
exit "$FAIL"
