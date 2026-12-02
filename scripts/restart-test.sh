#!/usr/bin/env bash
# Verifies orderly shutdown against a real daemon: live sandboxes are
# snapshotted on SIGTERM, no Firecracker process is left behind, and the
# snapshots are still there (and resumable) after a restart.
#
# It restarts the daemon, so it is not part of integration-test.sh, whose
# topics share one long-running daemon.
#
# SANDKILN_INTEGRATION_TEST_IMAGE=<registered-image-id> boots the sandboxes from
# that image (for example the init-mode image) instead of the daemon default.
# Firecracker processes are tracked by the pids of the daemon's own children,
# so other daemons on the same box do not change the result.
#
# Usage: scripts/restart-test.sh [base-url]
set -uo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BASE="${1:-http://127.0.0.1:7777}"
CTL="$SCRIPT_DIR/sandkilnd-ctl.sh"
PID_FILE="${SANDKILN_CTL_PID_FILE:-/tmp/sandkiln-daemon.pid}"
FAIL=0
ok()  { echo "  ok   - $1"; }
bad() { echo "  FAIL - $1"; FAIL=$((FAIL + 1)); }
json() { python3 -c "import sys,json;d=json.load(sys.stdin);print($1)"; }
AUTH=()
[ -n "${SANDKILN_AUTH_TOKEN:-}" ] && AUTH=(-H "Authorization: Bearer $SANDKILN_AUTH_TOKEN")
api() { curl -s "${AUTH[@]}" "$@"; }

run="restart-test-$$"
IMAGE_JSON=""
[ -n "${SANDKILN_INTEGRATION_TEST_IMAGE:-}" ] && IMAGE_JSON=",\"image_id\":\"$SANDKILN_INTEGRATION_TEST_IMAGE\""
echo "=== orderly shutdown ==="
"$CTL" status >/dev/null 2>&1 || { echo "daemon not running: start it first (scripts/sandkilnd-ctl.sh start)"; exit 2; }

for i in 1 2 3; do
  api -X POST "$BASE/sandboxes" -H 'content-type: application/json' -d "{\"name\":\"$run-$i\"$IMAGE_JSON}" -o /dev/null
done
pid="$(cat "$PID_FILE")"
children="$(pgrep -P "$pid" -x firecracker)"
before="$(echo "$children" | grep -c .)"
kill -TERM "$pid"
for _ in $(seq 1 120); do kill -0 "$pid" 2>/dev/null || break; sleep 0.5; done
kill -0 "$pid" 2>/dev/null && bad "daemon still running 60s after SIGTERM" || ok "daemon exited after SIGTERM"
[ "$before" -ge 3 ] && ok "the daemon had $before Firecracker children before the signal" || bad "expected 3 Firecracker children before the signal, saw $before"
alive=0; for c in $children; do kill -0 "$c" 2>/dev/null && alive=$((alive + 1)); done
[ "$alive" -eq 0 ] && ok "every Firecracker child exited with the daemon" || bad "$alive Firecracker child(ren) outlived the daemon"

# A snapshot that records a Firecracker release other than the running one must
# be refused on restore with a clear 409. Rewriting the recorded version on disk
# while the daemon is down stands in for "taken by an older release".
source "$SCRIPT_DIR/lib/daemon-config.sh"
load_daemon_config "$SCRIPT_DIR/../core/target/release/sandkilnd" "$(find_config_file)"
STATE_DIR="$(cfg state_dir "$HOME/sandkiln-tools/state")"
STATE_DIR="${STATE_DIR/#\~/$HOME}"
meta="$(grep -l "\"name\": \"$run-2\"" "$STATE_DIR"/snapshots/*/meta.json 2>/dev/null | head -1)"
if [ -n "$meta" ]; then
  recorded="$(json 'd.get("firecracker_version") or ""' < "$meta")"
  [ -n "$recorded" ] && ok "the snapshot recorded its Firecracker version ($recorded)" || bad "snapshot meta.json has no firecracker_version"
  python3 - "$meta" <<'PY'
import json, sys
p = sys.argv[1]
m = json.load(open(p))
m["firecracker_version"] = "v0.1.0"
json.dump(m, open(p, "w"), indent=2)
PY
else
  bad "could not find the meta.json of $run-2 to rewrite its recorded version"
fi

"$CTL" start --no-build >/dev/null 2>&1 || { bad "daemon failed to restart"; exit 1; }
names="$(api "$BASE/snapshots" | json '" ".join(sorted(s.get("name") or "" for s in d["snapshots"]))')"
for i in 1 2 3; do
  case " $names " in *" $run-$i "*) ok "sandbox $run-$i survived the restart as a snapshot" ;; *) bad "sandbox $run-$i was lost" ;; esac
done

sid="$(api "$BASE/snapshots" | json "next((s['id'] for s in d['snapshots'] if s.get('name')=='$run-1'), '')")"
rid="$(api -X POST "$BASE/snapshots/$sid/resume" | json 'd.get("id","")')"
out="$(api -m 20 -X POST "$BASE/sandboxes/$rid/exec" -H 'content-type: application/json' -d '{"command":"echo","args":["alive"]}')"
case "$out" in *alive*) ok "a snapshot taken at shutdown resumes and runs commands" ;; *) bad "resumed sandbox did not respond: $out" ;; esac

sid2="$(api "$BASE/snapshots" | json "next((s['id'] for s in d['snapshots'] if s.get('name')=='$run-2'), '')")"
code="$(api -o /tmp/restart-test-$$.json -w '%{http_code}' -X POST "$BASE/snapshots/$sid2/resume")"
msg="$(cat /tmp/restart-test-$$.json 2>/dev/null)"; rm -f /tmp/restart-test-$$.json
if [ "$code" = 409 ] && case "$msg" in *v0.1.0*) true ;; *) false ;; esac; then
  ok "resuming a snapshot from another Firecracker release is refused with 409 naming both versions"
else
  bad "expected 409 naming v0.1.0, got $code: $msg"
fi
still="$(api "$BASE/snapshots" | json "1 if any(s['id']=='$sid2' for s in d['snapshots']) else 0")"
[ "$still" = 1 ] && ok "the refused snapshot is left in place" || bad "the refused snapshot disappeared"

[ -n "$rid" ] && api -X DELETE "$BASE/sandboxes/$rid?keep=false" -o /dev/null
for i in 1 2 3; do
  s="$(api "$BASE/snapshots" | json "next((s['id'] for s in d['snapshots'] if s.get('name')=='$run-$i'), '')")"
  [ -n "$s" ] && api -X DELETE "$BASE/snapshots/$s" -o /dev/null
done
# A hard crash skips every cleanup. The per-sandbox egress chains it leaves in
# the kernel belong to nothing and must be removed when the next daemon starts.
# Reading the firewall needs root: without passwordless sudo this part is skipped.
echo; echo "=== hard crash: stale egress rules ==="
IPT=(iptables)
[ "$(id -u)" -ne 0 ] && IPT=(sudo -n iptables)
if ! "${IPT[@]}" -S >/dev/null 2>&1; then
  echo "  skip - cannot read iptables (needs root or passwordless sudo)"
else
  stale_count() { "${IPT[@]}" -S | grep -c -- 'SK-EG-' || true; }
  for i in 1 2 3; do
    api -X POST "$BASE/sandboxes" -H 'content-type: application/json' -d "{\"egress\":{\"mode\":\"deny_all\"},\"tags\":{\"crash\":\"$run\"}$IMAGE_JSON}" -o /dev/null
  done
  pid="$(cat "$PID_FILE")"
  orphans="$(pgrep -P "$pid" -x firecracker)"
  [ "$(stale_count)" -ge 3 ] && ok "three egress chains exist while the sandboxes run" || bad "expected egress chains for three sandboxes, saw $(stale_count) lines"
  kill -KILL "$pid"
  for _ in $(seq 1 20); do kill -0 "$pid" 2>/dev/null || break; sleep 0.25; done
  [ "$(stale_count)" -ge 3 ] && ok "the crash left the chains behind (the leak this guards against)" || bad "no chains left after a hard crash; the test is not exercising the leak"
  # The orphaned VMs are unowned processes the new daemon cannot adopt; stop only the ones this test started.
  for o in $orphans; do [ "$(cat "/proc/$o/comm" 2>/dev/null)" = firecracker ] && kill -KILL "$o" 2>/dev/null; done
  rm -f "$PID_FILE"
  "$CTL" start --no-build >/dev/null 2>&1 || { bad "daemon failed to restart after the crash"; exit 1; }
  left="$(stale_count)"
  [ "$left" -eq 0 ] && ok "the restarted daemon removed every stale egress chain and jump rule" || bad "$left stale egress line(s) remain after restart"
  fresh="$(api -X POST "$BASE/sandboxes" -H 'content-type: application/json' -d "{\"tags\":{\"crash\":\"$run\"}$IMAGE_JSON}" | json 'd.get("id","")')"
  out="$(api -m 20 -X POST "$BASE/sandboxes/$fresh/exec" -H 'content-type: application/json' -d '{"command":"echo","args":["alive"]}')"
  case "$out" in *alive*) ok "a sandbox created after the crash runs" ;; *) bad "sandbox created after the crash did not respond: $out" ;; esac
  [ -n "$fresh" ] && api -X DELETE "$BASE/sandboxes/$fresh?keep=false" -o /dev/null
fi

echo; [ "$FAIL" -eq 0 ] && echo "restart test: passed" || echo "restart test: $FAIL failed"
exit "$FAIL"
