section "pre-warmed pools"
# A pool matches any create with the same image, vcpu and memory, and the
# whole suite runs topics concurrently with the default shape. Each pool here
# therefore uses a memory size no other topic uses, so a create from another
# topic can neither consume its warm snapshot nor count against its
# max_count (that interference caused intermittent warm_ready and claimed
# mismatches, finding 27).
POOL_MEM=192
MAX_POOL_MEM=160
# Waits for real replenishment (a real cold boot + pause + snapshot +
# stop, see crate::pool_replenisher) to happen against the live daemon --
# no mocking the timing. A pool's replenish interval is a fixed 2s (see
# pool_replenisher::CHECK_INTERVAL), so this polls rather than assuming a
# fixed sleep is enough.
wait_for_warm() {
  local pool_id="$1" want="$2" tries=0 ready
  # 30 tries * 2s = 60s, not 30s: this suite's topics now run concurrently
  # (see scripts/integration-test.sh), so a real cold boot + snapshot here
  # competes for CPU/host resources with whatever else is mid-boot in
  # another topic at the same moment -- a bound tuned for "the only thing
  # happening on the box" was too tight once that stopped being true.
  while [ "$tries" -lt 30 ]; do
    req GET /pools >/dev/null
    # `extract` only handles a plain top-level field, and this needs to
    # find one pool by id within a list -- read it directly with jq/grep
    # here instead of going through that helper.
    if command -v jq >/dev/null 2>&1; then
      ready="$(jq -r ".pools[] | select(.id==\"$pool_id\") | .warm_ready" < "$WORKDIR/resp.json")"
    else
      ready="$(grep -o "\"id\":\"$pool_id\"[^}]*\"warm_ready\":[0-9]*" "$WORKDIR/resp.json" | grep -o '[0-9]*$')"
    fi
    [ "${ready:-0}" -ge "$want" ] && return 0
    tries=$((tries + 1))
    sleep 2
  done
  return 1
}

status="$(req POST /pools "{\"id\":\"it-pool-$$\",\"warm_count\":1,\"mem_size_mib\":$POOL_MEM}")"
assert_status "create a pool" 200 "$status"
CREATED_POOLS+=("it-pool-$$")

if wait_for_warm "it-pool-$$" 1; then
  pass "pool replenished a warm snapshot in the background"
else
  fail "pool never became warm within 60s"
fi

status="$(req GET /pools)"
assert_status "list pools" 200 "$status"
pools_body="$(cat "$WORKDIR/resp.json")"
assert_contains "pool list includes the configured pool" "$pools_body" "it-pool-$$"

# A plain create with no drives/rate_limit and the pool's own (default)
# resource config matches and claims -- fast enough to distinguish from a
# cold create, though this doesn't assert a specific number (see
# `docs/benchmarks.md` for real measured numbers; a
# shared, variable-load dev box makes a hard latency assertion flaky).
claim_phase_count() { # claim_phase_count <phase>: claim_phase_duration_ms_count so far (only ever grows, so safe under concurrent topics)
  curl -s "$BASE_URL/metrics" | sed -n "s/^claim_phase_duration_ms_count{phase=\"$1\"} //p"
}
claims_before="$(claim_phase_count total)"
status="$(req POST /sandboxes "{\"name\":\"it-pool-claim-$$\",\"mem_size_mib\":$POOL_MEM,\"tags\":{\"suite\":\"integration\",\"case\":\"pool\"}}")"
assert_status "claim a sandbox from the pool" 200 "$status"
CLAIMED_SBX="$(extract id < "$WORKDIR/resp.json")"
if [ -z "$CLAIMED_SBX" ]; then
  fail "claimed sandbox returned no id — aborting remaining pool checks"
else
  CREATED_SANDBOXES+=("$CLAIMED_SBX")

  status="$(req GET /pools)"
  pool_after_claim="$(cat "$WORKDIR/resp.json")"
  assert_contains "warm_ready dropped after the claim" "$pool_after_claim" "\"warm_ready\":0"

  # The claimed sandbox must carry the CALLER's real name/tags, not
  # pool_replenisher's placeholder ones -- the whole point of overwriting
  # identity post-resume in claim_from_pool.
  status="$(req GET /sandboxes)"
  list_body="$(cat "$WORKDIR/resp.json")"
  assert_contains "claimed sandbox's real name is visible in the sandbox list" "$list_body" "it-pool-claim-$$"

  status="$(req POST "/sandboxes/$CLAIMED_SBX/exec" '{"command":"echo","args":["pool-claimed-sandbox-is-alive"]}')"
  assert_status "claimed sandbox actually responds to exec (the post-resume health check passed)" 200 "$status"
  assert_contains "exec output is real, not stale" "$(cat "$WORKDIR/resp.json")" "pool-claimed-sandbox-is-alive"

  claims_after="$(claim_phase_count total)"
  if [ -n "$claims_before" ] && [ -n "$claims_after" ] && [ "$claims_after" -gt "$claims_before" ]; then
    pass "the claim was recorded in claim_phase_duration_ms (total count $claims_before -> $claims_after)"
  else
    fail "claim_phase_duration_ms{phase=\"total\"} did not grow ('$claims_before' -> '$claims_after')"
  fi
  assert_contains "the health check phase was recorded too" "$(curl -s "$BASE_URL/metrics")" 'claim_phase_duration_ms_count{phase="health_check"}'

  # MMDS must reflect the caller's real identity too -- see
  # sandkiln_vmm::vm::Vm::update_metadata's doc comment for why a resumed
  # VM needs a full PUT /mmds/config + PUT /mmds, not a bare PATCH.
  # Retried briefly: this exec-over-vsock check above already proved the
  # resumed guest is up, but MMDS rides the guest's separate network
  # readiness path, which has its own brief settling window right after a
  # resume, especially under this dev box's own concurrent load from
  # other tests/replenishment running at the same time -- 15 tries, not
  # 8, now that this suite's topics run concurrently by default (see
  # scripts/integration-test.sh) and really can stretch that window.
  mmds_ok=""
  for _ in $(seq 1 15); do
    status="$(req POST "/sandboxes/$CLAIMED_SBX/exec" "{\"command\":\"sh\",\"args\":[\"-c\",\"TOKEN=\$(curl -s -X PUT http://169.254.169.254/latest/api/token -H \\\"X-metadata-token-ttl-seconds: 21600\\\") && curl -s -H \\\"X-metadata-token: \$TOKEN\\\" -H \\\"Accept: application/json\\\" http://169.254.169.254/\"]}")"
    mmds_body="$(cat "$WORKDIR/resp.json")"
    case "$mmds_body" in
      *"it-pool-claim-$$"*) mmds_ok="yes"; break ;;
    esac
    sleep 1
  done
  assert_status "exec fetching MMDS content from the claimed sandbox" 200 "$status"
  assert_eq "MMDS content reflects the claimed sandbox's real name, not the pool's placeholder" "yes" "${mmds_ok:-no (last response: $mmds_body)}"

  status="$(req DELETE "/sandboxes/$CLAIMED_SBX?keep=false")"
  assert_status "stop the claimed sandbox" 204 "$status"
  CREATED_SANDBOXES=("${CREATED_SANDBOXES[@]/$CLAIMED_SBX}")
fi

# A create with drives, or a custom rate_limit, must never match a pool
# (both are baked into a VM's boot-time state, which a warm snapshot
# never has) -- it should still succeed via a normal cold create, not
# error, and must leave the pool's own warm snapshot untouched.
if wait_for_warm "it-pool-$$" 1; then
  status="$(req POST /sandboxes "{\"rate_limit\":{\"bandwidth_bytes_per_sec\":1000000}}")"
  assert_status "a create with a custom rate_limit bypasses the pool and still succeeds" 200 "$status"
  BYPASS_SBX="$(extract id < "$WORKDIR/resp.json")"
  [ -n "$BYPASS_SBX" ] && CREATED_SANDBOXES+=("$BYPASS_SBX")

  status="$(req GET /pools)"
  pool_after_bypass="$(cat "$WORKDIR/resp.json")"
  assert_contains "the pool's warm snapshot is untouched by a request it can't match" "$pool_after_bypass" "\"warm_ready\":1"

  if [ -n "$BYPASS_SBX" ]; then
    status="$(req DELETE "/sandboxes/$BYPASS_SBX?keep=false")"
    assert_status "stop the rate-limited (pool-bypassing) sandbox" 204 "$status"
    CREATED_SANDBOXES=("${CREATED_SANDBOXES[@]/$BYPASS_SBX}")
  fi
else
  fail "pool never re-warmed after the first claim within 60s — skipping the bypass check"
fi

# Deleting a pool must clean up whatever it still has warm, not leak it
# as an orphaned, untracked snapshot on disk. Compared by exact id set,
# not a before/after total count -- this suite's topic files run
# concurrently against one shared daemon (see scripts/integration-test.sh),
# so another topic's own snapshot churn happening in this same window
# must not make this assertion flaky in either direction.
# Only this pool's own snapshots, found by the tag the replenisher puts on them.
# Comparing every snapshot would also count the default warm pool's churn (its
# warm snapshots are claimed and replaced all the time while the suite runs).
snapshot_ids() {
  python3 -c 'import sys, json
pool = sys.argv[1]
print("\n".join(s["id"] for s in json.load(sys.stdin)["snapshots"] if (s.get("tags") or {}).get("sandkiln.pool") == pool))' "it-pool-$$" < "$WORKDIR/resp.json"
}

req GET /snapshots >/dev/null
ids_before_delete="$(snapshot_ids | sort)"

status="$(req DELETE "/pools/it-pool-$$")"
assert_status "delete the pool" 204 "$status"
CREATED_POOLS=("${CREATED_POOLS[@]/it-pool-$$}")

status="$(req GET /pools)"
assert_not_contains "deleted pool no longer appears in the pool list" "$(cat "$WORKDIR/resp.json")" "it-pool-$$"

req GET /snapshots >/dev/null
ids_after_delete="$(snapshot_ids | sort)"
removed_count="$(comm -23 <(printf '%s\n' "$ids_before_delete") <(printf '%s\n' "$ids_after_delete") | grep -c .)"
assert_eq "deleting the pool also cleaned up exactly its own warm snapshot" "1" "$removed_count"

status="$(req DELETE "/pools/it-pool-$$")"
assert_status "deleting an already-deleted pool is a 404" 404 "$status"

section "pre-warmed pools: a pool wanting more than one warm instance fills up"
# Regression: the replenisher used to boot through the normal create path,
# which matched its own pool and resumed the pool's warm snapshot, so a pool
# with warm_count 2 stayed at 1 forever.
FILL_POOL_MEM=224
status="$(req POST /pools "{\"id\":\"it-pool-fill-$$\",\"warm_count\":2,\"mem_size_mib\":$FILL_POOL_MEM}")"
assert_status "create a pool with warm_count 2" 200 "$status"
CREATED_POOLS+=("it-pool-fill-$$")
if wait_for_warm "it-pool-fill-$$" 2; then
  pass "a pool with warm_count 2 reaches 2 warm instances"
else
  fail "a pool with warm_count 2 never reached 2 warm instances"
fi
status="$(req DELETE "/pools/it-pool-fill-$$")"
assert_status "delete the filled pool" 204 "$status"

section "pre-warmed pools: max_count ceiling and queueing"
# warm_count: 0 here deliberately -- this section is only about the
# max_count/claimed-count lifecycle, not replenishment (already covered
# above), so every claim below cold-creates under capacity rather than
# resuming anything.
status="$(req POST /pools "{\"id\":\"it-pool-max-$$\",\"warm_count\":0,\"max_count\":1,\"mem_size_mib\":$MAX_POOL_MEM}")"
assert_status "create a pool with max_count: 1" 200 "$status"
CREATED_POOLS+=("it-pool-max-$$")

pool_claimed() {
  req GET /pools >/dev/null
  if command -v jq >/dev/null 2>&1; then
    jq -r ".pools[] | select(.id==\"it-pool-max-$$\") | .claimed" < "$WORKDIR/resp.json"
  else
    grep -o "\"id\":\"it-pool-max-$$\"[^}]*\"claimed\":[0-9]*" "$WORKDIR/resp.json" | grep -o '[0-9]*$'
  fi
}

status="$(req POST /sandboxes "{\"name\":\"it-pool-max-1-$$\",\"mem_size_mib\":$MAX_POOL_MEM}")"
assert_status "first claim succeeds and cold-creates under max_count headroom" 200 "$status"
SBX_MAX_1="$(extract id < "$WORKDIR/resp.json")"
if [ -z "$SBX_MAX_1" ]; then
  fail "first max_count claim returned no id — aborting max_count checks"
else
  CREATED_SANDBOXES+=("$SBX_MAX_1")
  assert_eq "pool reports 1 claimed instance after the first create" "1" "$(pool_claimed)"

  # A second concurrent claim has nothing warm and no room (max_count: 1,
  # already at capacity) -- it must queue rather than reject outright or
  # silently exceed the ceiling. Backgrounded so this script can confirm
  # it's still pending, then free the slot and confirm it completes
  # promptly afterward (a real, event-driven wakeup, not a fixed poll
  # interval -- see Pool::notify's doc comment). A raw curl of its own,
  # not the shared `req` helper -- `req` always writes to the one shared
  # $WORKDIR/resp.json, which this script's own foreground calls (the
  # DELETE below, then more `req` calls afterward) would race and
  # clobber while this is still in flight.
  curl -s -o "$WORKDIR/pool-max-2-resp.json" -X POST "$BASE_URL/sandboxes" \
    -H 'Content-Type: application/json' "${AUTH_HEADER[@]}" -d "$(with_test_image "{\"name\":\"it-pool-max-2-$$\",\"mem_size_mib\":$MAX_POOL_MEM}")" &
  QUEUED_PID=$!
  sleep 4
  if kill -0 "$QUEUED_PID" 2>/dev/null; then
    pass "a second claim at max_count queues instead of rejecting or exceeding the ceiling"
  else
    fail "a second claim at max_count returned immediately -- expected it to queue"
  fi

  status="$(req DELETE "/sandboxes/$SBX_MAX_1?keep=false")"
  assert_status "stop the first max_count sandbox, freeing its slot" 204 "$status"
  CREATED_SANDBOXES=("${CREATED_SANDBOXES[@]/$SBX_MAX_1}")

  # The queued claim should wake up promptly once the slot frees -- not
  # wait out its own ~30s queue timeout. A generous but bounded wait,
  # not a magic-number sleep tuned to pass by luck.
  wait_ok=""
  for _ in $(seq 1 15); do
    kill -0 "$QUEUED_PID" 2>/dev/null || { wait_ok="yes"; break; }
    sleep 1
  done
  wait "$QUEUED_PID" 2>/dev/null
  if [ "$wait_ok" = "yes" ]; then
    pass "the queued claim woke up and completed promptly once a slot freed, not after the full queue timeout"
  else
    fail "the queued claim did not complete within 15s of a slot freeing up"
  fi

  SBX_MAX_2="$(extract id < "$WORKDIR/pool-max-2-resp.json")"
  if [ -z "$SBX_MAX_2" ]; then
    fail "queued claim produced no sandbox id ($(cat "$WORKDIR/pool-max-2-resp.json"))"
  else
    CREATED_SANDBOXES+=("$SBX_MAX_2")
    assert_eq "pool reports 1 claimed instance again after the queued claim completed" "1" "$(pool_claimed)"

    status="$(req DELETE "/sandboxes/$SBX_MAX_2?keep=false")"
    assert_status "stop the second max_count sandbox" 204 "$status"
    CREATED_SANDBOXES=("${CREATED_SANDBOXES[@]/$SBX_MAX_2}")
    assert_eq "pool reports 0 claimed instances once both are stopped" "0" "$(pool_claimed)"
  fi
fi

# The full ~30s queue-timeout-then-503 path is deliberately not exercised
# here -- it would add a mandatory ~30s to every run of this suite for a
# path already verified manually against a live daemon (a held sandbox
# with nothing freeing its pool's only slot; the second claim returned a
# real 503 with a clear message after exactly 30.0s). Same tradeoff this
# suite already makes for the sqlite-history restart case (see
# 16-sandbox-history.sh) -- not everything worth verifying once needs to
# cost every future run.
status="$(req DELETE "/pools/it-pool-max-$$")"
assert_status "delete the max_count pool" 204 "$status"
CREATED_POOLS=("${CREATED_POOLS[@]/it-pool-max-$$}")
