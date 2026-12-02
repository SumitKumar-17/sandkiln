section "per-sandbox maximum lifetime"

# A sandbox created with max_lifetime_secs is destroyed by the lifetime reaper
# (full destroy, nothing snapshotted) and its history row ends as
# lifetime_exceeded. The daemon-wide max_sandboxes and
# max_sandbox_lifetime_secs need a daemon started with them, so they are
# covered by scripts/limits-test.sh instead. Compares exact ids, never counts.

status="$(req POST /sandboxes '{"max_lifetime_secs":0}')"
assert_status "max_lifetime_secs of 0 is rejected" 400 "$status"
assert_contains "the error names the field" "$(cat "$WORKDIR/resp.json")" "max_lifetime_secs"

status="$(req POST /sandboxes '{"max_lifetime_secs":-5}')"
if [ "$status" = 400 ] || [ "$status" = 422 ]; then pass "a negative max_lifetime_secs is rejected ($status)"; else fail "a negative max_lifetime_secs was accepted (http $status)"; fi

status="$(req POST /sandboxes/get-or-create "{\"name\":\"it-life-bad-$$\",\"max_lifetime_secs\":0}")"
assert_status "get-or-create validates max_lifetime_secs too" 400 "$status"

status="$(req POST /sandboxes '{"tags":{"suite":"integration","case":"lifetime"},"max_lifetime_secs":4}')"
assert_status "create a sandbox that may run for 4 seconds" 200 "$status"
SBX_LIFE="$(extract id < "$WORKDIR/resp.json")"
status="$(req POST /sandboxes '{"tags":{"suite":"integration","case":"lifetime-control"}}')"
assert_status "create a control sandbox with no lifetime" 200 "$status"
SBX_LIFE_CONTROL="$(extract id < "$WORKDIR/resp.json")"
[ -n "$SBX_LIFE_CONTROL" ] && CREATED_SANDBOXES+=("$SBX_LIFE_CONTROL")

if [ -z "$SBX_LIFE" ]; then
  fail "create with max_lifetime_secs returned no id -- aborting lifetime checks"
else
  CREATED_SANDBOXES+=("$SBX_LIFE")
  status="$(req POST "/sandboxes/$SBX_LIFE/exec" '{"command":"echo","args":["alive"]}')"
  assert_status "the sandbox works before its lifetime is up" 200 "$status"

  gone=0
  for _ in $(seq 1 20); do
    status="$(req POST "/sandboxes/$SBX_LIFE/exec" '{"command":"true"}')"
    if [ "$status" = 404 ]; then gone=1; break; fi
    sleep 1
  done
  if [ "$gone" -eq 1 ]; then pass "the sandbox was destroyed after its lifetime (calls to it are 404)"; else fail "the sandbox was still alive 20s after a 4s lifetime"; fi

  status="$(req GET /sandboxes)"
  assert_not_contains "it left the live list" "$(cat "$WORKDIR/resp.json")" "\"id\":\"$SBX_LIFE\""

  status="$(req GET "/sandboxes/history?limit=1000")"
  hist="$(python3 -c "
import json,sys
rows=[r for r in json.load(sys.stdin)['history'] if r['id']=='$SBX_LIFE']
print(rows[0].get('end_reason') if rows else 'missing')" < "$WORKDIR/resp.json" 2>/dev/null)"
  assert_eq "its history row ended as lifetime_exceeded" lifetime_exceeded "$hist"

  status="$(req GET /snapshots)"
  assert_not_contains "nothing was snapshotted for it" "$(cat "$WORKDIR/resp.json")" "\"source_sandbox_id\":\"$SBX_LIFE\""
  CREATED_SANDBOXES=("${CREATED_SANDBOXES[@]/$SBX_LIFE}")
fi

if [ -n "$SBX_LIFE_CONTROL" ]; then
  status="$(req POST "/sandboxes/$SBX_LIFE_CONTROL/exec" '{"command":"echo","args":["still-here"]}')"
  assert_status "a sandbox with no lifetime is untouched" 200 "$status"
fi

metrics="$(curl -s "$BASE_URL/metrics")"
assert_contains "/metrics exposes the lifetime expiration counter" "$metrics" "sandbox_lifetime_expirations_total"
assert_contains "/metrics exposes the limit rejection counter" "$metrics" "sandbox_limit_rejections_total"
