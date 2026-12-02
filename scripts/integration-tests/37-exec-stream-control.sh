section "exec-stream process control: kill, stdin, timeout, and live PTY resize"

# Needs a guest agent that has the session registry (the image's agent must be
# rebuilt with the daemon): an older agent answers kill and stdin with a 409
# saying so, which is checked in the unit tests, not here.

status="$(req POST /sandboxes '{"tags":{"suite":"integration","case":"exec-stream-control"}}')"
assert_status "create sandbox for process control" 200 "$status"
SBX_CTL="$(extract id < "$WORKDIR/resp.json")"
if [ -z "$SBX_CTL" ]; then
  fail "create sandbox for process control returned no id -- aborting these checks"
else
  CREATED_SANDBOXES+=("$SBX_CTL")
  stream() { # stream <json-body>: starts a session, prints its id
    req POST "/sandboxes/$SBX_CTL/exec-stream" "$1" >/dev/null
    extract id < "$WORKDIR/resp.json"
  }
  session_field() { # session_field <session-id> <field>: a field of that session in the list
    req GET "/sandboxes/$SBX_CTL/exec-stream" >/dev/null
    python3 -c "
import json,sys
for s in json.load(sys.stdin)['sessions']:
    if s['id'] == '$1':
        v = s['$2']
        print('null' if v is None else str(v).lower())" < "$WORKDIR/resp.json"
  }
  wait_exit() { # wait_exit <session-id> <seconds>: prints the exit code once the session has one
    local i code
    for i in $(seq 1 "$(($2 * 4))"); do
      code="$(session_field "$1" exit_code)"
      if [ "$code" != null ] && [ -n "$code" ]; then echo "$code"; return; fi
      sleep 0.25
    done
    echo none
  }
  sleepers() { # how many `sleep 300` processes are alive in the guest
    req POST "/sandboxes/$SBX_CTL/exec" '{"command":"sh","args":["-c","ps -eo args | grep -c \"[s]leep 300\""]}' >/dev/null
    extract stdout < "$WORKDIR/resp.json" | tr -d '[:space:]'
  }

  # ---- validation, before anything runs
  status="$(req POST "/sandboxes/$SBX_CTL/exec-stream" '{"command":"true","timeout_secs":0}')"
  assert_status "a stream timeout of 0 is rejected" 400 "$status"
  status="$(req POST "/sandboxes/$SBX_CTL/exec-stream" '{"command":"true","timeout_secs":99999999}')"
  assert_status "a stream timeout past the maximum is rejected" 400 "$status"
  status="$(req DELETE "/sandboxes/$SBX_CTL/exec-stream/no-such-session")"
  assert_status "killing an unknown session is 404" 404 "$status"
  status="$(req POST "/sandboxes/$SBX_CTL/exec-stream/no-such-session/stdin" '{"text":"x"}')"
  assert_status "writing to an unknown session is 404" 404 "$status"

  # ---- kill: SIGTERM takes the whole process tree, and nothing is left behind
  before="$(sleepers)"
  S_TREE="$(stream '{"command":"sh","args":["-c","sleep 300 & sleep 300 & wait"]}')"
  for _ in $(seq 1 40); do [ "$(sleepers)" -ge $((before + 3)) ] && break; sleep 0.25; done
  # Three matches: the shell (its own command line names `sleep 300`) and its two children.
  assert_eq "the session's shell and both children are running" "$((before + 3))" "$(sleepers)"
  status="$(req DELETE "/sandboxes/$SBX_CTL/exec-stream/$S_TREE")"
  assert_status "kill the session" 200 "$status"
  body="$(cat "$WORKDIR/resp.json")"
  assert_contains "it reports a signal was sent" "$body" '"signaled":true'
  assert_contains "SIGTERM ended it, exit code 128+15" "$body" '"exit_code":143'
  assert_contains "it did not need SIGKILL" "$body" '"escalated":false'
  assert_contains "it is not reported as a timeout" "$body" '"timed_out":false'
  assert_eq "no child of the killed session is left running" "$before" "$(sleepers)"

  # ---- kill is safe to repeat
  status="$(req DELETE "/sandboxes/$SBX_CTL/exec-stream/$S_TREE")"
  assert_status "killing a finished session again is 200" 200 "$status"
  assert_contains "and says nothing was signaled" "$(cat "$WORKDIR/resp.json")" '"signaled":false'

  # ---- a process that ignores SIGTERM is escalated to SIGKILL after the grace
  S_STUBBORN="$(stream '{"command":"sh","args":["-c","trap \"\" TERM; while true; do sleep 1; done"]}')"
  sleep 0.5
  started=$SECONDS
  status="$(req DELETE "/sandboxes/$SBX_CTL/exec-stream/$S_STUBBORN?grace_secs=1")"
  elapsed=$((SECONDS - started))
  assert_status "kill a process that ignores SIGTERM" 200 "$status"
  body="$(cat "$WORKDIR/resp.json")"
  assert_contains "it was escalated to SIGKILL" "$body" '"escalated":true'
  assert_contains "exit code 128+9" "$body" '"exit_code":137'
  if [ "$elapsed" -le 8 ]; then pass "the escalation happened within the grace plus settle time (${elapsed}s)"; else fail "escalation took ${elapsed}s"; fi

  status="$(req DELETE "/sandboxes/$SBX_CTL/exec-stream/$S_STUBBORN?signal=usr1")"
  assert_status "an unknown signal name is rejected" 400 "$status"
  status="$(req DELETE "/sandboxes/$SBX_CTL/exec-stream/$S_STUBBORN?grace_secs=61")"
  assert_status "a grace past the maximum is rejected" 400 "$status"

  # ---- timeout: the guest itself kills the group and marks the session
  S_TIMEOUT="$(stream '{"command":"sleep","args":["300"],"timeout_secs":2}')"
  code="$(wait_exit "$S_TIMEOUT" 12)"
  assert_eq "a session that hits its timeout exits 128+15" 143 "$code"
  assert_eq "and is marked timed out" true "$(session_field "$S_TIMEOUT" timed_out)"
  assert_eq "its sleep child is gone too" "$before" "$(sleepers)"
  S_QUICK="$(stream '{"command":"echo","args":["quick"],"timeout_secs":30}')"
  assert_eq "a session that ends before its timeout exits normally" 0 "$(wait_exit "$S_QUICK" 10)"
  assert_eq "and is not marked timed out" false "$(session_field "$S_QUICK" timed_out)"

  # ---- stdin: bytes go in, close gives end of input, and the process proves it got them
  S_IN="$(stream '{"command":"sh","args":["-c","cat > /tmp/stdin-it.out"],"stdin":true}')"
  assert_eq "the session lists as having stdin" true "$(session_field "$S_IN" stdin)"
  status="$(req POST "/sandboxes/$SBX_CTL/exec-stream/$S_IN/stdin" '{"text":"hello "}')"
  assert_status "write text to stdin" 200 "$status"
  assert_contains "it reports the bytes accepted" "$(cat "$WORKDIR/resp.json")" '"written":6'
  status="$(req POST "/sandboxes/$SBX_CTL/exec-stream/$S_IN/stdin" '{"data_base64":"d29ybGQK","close":true}')"
  assert_status "write base64 bytes and close" 200 "$status"
  assert_eq "closing stdin ended the process" 0 "$(wait_exit "$S_IN" 10)"
  req POST "/sandboxes/$SBX_CTL/exec" '{"command":"cat","args":["/tmp/stdin-it.out"]}' >/dev/null
  assert_eq "the process received exactly what was written" "hello world" "$(extract stdout < "$WORKDIR/resp.json" | tr -d '\n')"
  status="$(req POST "/sandboxes/$SBX_CTL/exec-stream/$S_IN/stdin" '{"text":"late"}')"
  assert_status "writing to a finished session is 409" 409 "$status"

  S_NOIN="$(stream '{"command":"sleep","args":["300"]}')"
  status="$(req POST "/sandboxes/$SBX_CTL/exec-stream/$S_NOIN/stdin" '{"text":"x"}')"
  assert_status "writing to a session started without stdin is 409" 409 "$status"
  status="$(req POST "/sandboxes/$SBX_CTL/exec-stream/$S_NOIN/stdin" '{}')"
  assert_status "an empty stdin request is rejected" 400 "$status"
  status="$(req POST "/sandboxes/$SBX_CTL/exec-stream/$S_NOIN/stdin" '{"text":"a","data_base64":"YQ=="}')"
  assert_status "text and data_base64 together are rejected" 400 "$status"
  req DELETE "/sandboxes/$SBX_CTL/exec-stream/$S_NOIN?signal=kill" >/dev/null

  S_CLOSED="$(stream '{"command":"cat","stdin":true}')"
  req POST "/sandboxes/$SBX_CTL/exec-stream/$S_CLOSED/stdin" '{"close":true}' >/dev/null
  assert_eq "closing stdin alone ends cat" 0 "$(wait_exit "$S_CLOSED" 10)"

  # ---- an input the process never reads fills the buffer instead of hanging the agent
  S_DEAF="$(stream '{"command":"sleep","args":["300"],"stdin":true}')"
  big="$(head -c 100000 /dev/zero | tr '\0' 'x')"
  refused=0
  for _ in $(seq 1 120); do
    status="$(req POST "/sandboxes/$SBX_CTL/exec-stream/$S_DEAF/stdin" "{\"text\":\"$big\"}")"
    if [ "$status" = 429 ]; then refused=1; break; fi
  done
  assert_eq "writes to a process that never reads are refused with 429, not queued forever" 1 "$refused"
  status="$(req POST "/sandboxes/$SBX_CTL/exec" '{"command":"true"}')"
  assert_status "the agent still answers while that input is stuck" 200 "$status"
  req DELETE "/sandboxes/$SBX_CTL/exec-stream/$S_DEAF?signal=kill" >/dev/null

  # ---- live PTY resize
  if ! command -v node >/dev/null 2>&1; then
    echo "  skip - node not found on PATH, skipping the PTY resize check"
  elif node "$SCRIPT_DIR/lib/pty-resize-check.mjs" "$BASE_URL" "$SBX_CTL" "$AUTH_TOKEN" >"$WORKDIR/pty-resize.txt" 2>&1; then
    pass "PTY resize: the shell saw 24x80 at open, then SIGWINCH and 40x120 after the resize frame"
  else
    fail "PTY resize ($(tr '\n' ' ' <"$WORKDIR/pty-resize.txt"))"
  fi

  req DELETE "/sandboxes/$SBX_CTL?keep=false" >/dev/null
  CREATED_SANDBOXES=("${CREATED_SANDBOXES[@]/$SBX_CTL}")
fi
