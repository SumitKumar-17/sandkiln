section "egress safety defaults: a sandbox cannot reach host services"

# A service on the daemon host bound to 0.0.0.0 must be unreachable from a
# sandbox, through the gateway address and through the host's LAN address, with
# and without a per-sandbox egress policy that allows it. Before the always-on
# rules existed a guest got an HTTP 200 from both (recorded in
# docs/design-notes/egress-firewall.md). Needs to run on the daemon's host
# (it starts the listener itself), and assumes egress_safety_defaults is on,
# its default.
#
# The listener is dual-stack (`::`), so it also answers on IPv6 link-local.
#
# A dropped connect times out; a refused one means the packet got through to a
# closed port, so "not a timeout" is the proof for what must stay reachable.

case "$BASE_URL" in
  http://127.0.0.1:*|http://localhost:*) on_daemon_host=1 ;;
  *) on_daemon_host=0 ;;
esac

if [ "$on_daemon_host" -eq 0 ] || ! command -v python3 >/dev/null 2>&1; then
  echo "  skip - needs python3 and a daemon on this host (loopback BASE_URL)"
else
  HOST_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("0.0.0.0",0)); print(s.getsockname()[1])')"
  timeout 240 python3 -m http.server "$HOST_PORT" --bind :: >/dev/null 2>&1 &
  LISTENER_PID=$!
  for _ in $(seq 1 20); do curl -s -o /dev/null "http://127.0.0.1:$HOST_PORT/" && break; sleep 0.1; done
  if curl -s -o /dev/null "http://127.0.0.1:$HOST_PORT/"; then
    pass "control: the host service answers on the host itself (port $HOST_PORT)"
  else
    fail "control: the host service did not start on port $HOST_PORT"
  fi
  HOST_LAN_IP="$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p' | head -1)"

  # Exit code of a TCP connect from inside the guest: 10 connected, 11 refused
  # (the packet arrived at a closed port), 12 timed out (dropped).
  PROBE='import socket,sys\nh,p=sys.argv[1],int(sys.argv[2])\ntry:\n socket.create_connection((h,p),3);sys.exit(10)\nexcept socket.timeout:\n sys.exit(12)\nexcept ConnectionRefusedError:\n sys.exit(11)\nexcept OSError:\n sys.exit(13)'
  probe() { # probe <sandbox-id> <host> <port>: prints open, refused, timeout or error
    req POST "/sandboxes/$1/exec" "{\"command\":\"python3\",\"args\":[\"-c\",\"$PROBE\",\"$2\",\"$3\"]}" >/dev/null
    case "$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("exit_code"))' < "$WORKDIR/resp.json")" in
      10) echo open ;; 11) echo refused ;; 12) echo timeout ;; *) echo error ;;
    esac
  }

  check_sandbox() { # check_sandbox <label> <sandbox-id>
    local label="$1" id="$2" gateway out
    req POST "/sandboxes/$id/exec" '{"command":"sh","args":["-c","ip route | awk \"/^default/ {print \\$3}\""]}' >/dev/null
    gateway="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("stdout","").strip())' < "$WORKDIR/resp.json")"
    if [ -z "$gateway" ]; then fail "$label: could not read the guest's gateway"; return; fi

    out="$(probe "$id" "$gateway" "$HOST_PORT")"
    assert_eq "$label: the host service through the gateway address is dropped" timeout "$out"
    if [ -n "$HOST_LAN_IP" ]; then
      out="$(probe "$id" "$HOST_LAN_IP" "$HOST_PORT")"
      assert_eq "$label: the host service through the host's LAN address is dropped" timeout "$out"
    fi
    bridge_dev="$(ip -o -4 addr show 2>/dev/null | awk -v g="$gateway/" 'index($4, g) == 1 {print $2; exit}')"
    host_ll="$(ip -6 -o addr show dev "$bridge_dev" scope link 2>/dev/null | sed -n 's/.*inet6 \([^/ ]*\).*/\1/p' | head -1)"
    if [ -n "$host_ll" ]; then
      out="$(probe "$id" "$host_ll%eth0" "$HOST_PORT")"
      assert_eq "$label: the host service over the bridge's IPv6 link-local address is dropped" timeout "$out"
    fi
    out="$(probe "$id" "$gateway" 53)"
    if [ "$out" = open ] || [ "$out" = refused ]; then pass "$label: DNS on the gateway is still reachable ($out)"; else fail "$label: DNS on the gateway is blocked ($out)"; fi

    req POST "/sandboxes/$id/exec" "{\"command\":\"ping\",\"args\":[\"-c1\",\"-W2\",\"$gateway\"]}" >/dev/null
    out="$(python3 -c 'import json,sys; print(json.load(sys.stdin).get("exit_code"))' < "$WORKDIR/resp.json")"
    assert_eq "$label: ping to the gateway still works" 0 "$out"
  }

  status="$(req POST /sandboxes '{"tags":{"suite":"integration","case":"egress-safety-default"}}')"
  assert_status "create a sandbox with no egress policy" 200 "$status"
  SBX_SAFE="$(extract id < "$WORKDIR/resp.json")"
  if [ -n "$SBX_SAFE" ]; then
    CREATED_SANDBOXES+=("$SBX_SAFE")
    check_sandbox "default policy" "$SBX_SAFE"
  fi

  # An allow_cidrs entry for the very address the host service listens on must
  # not reopen it: the always-on chain is consulted before the policy's own.
  allow="0.0.0.0/0"
  [ -n "$HOST_LAN_IP" ] && allow="$HOST_LAN_IP/32"
  status="$(req POST /sandboxes "{\"tags\":{\"suite\":\"integration\",\"case\":\"egress-safety-allow\"},\"egress\":{\"mode\":\"deny_all\",\"allow_cidrs\":[\"$allow\",\"169.254.0.0/16\",\"172.16.0.0/24\"]}}")"
  assert_status "create a sandbox whose policy allows the host's own address" 200 "$status"
  SBX_SAFE_ALLOW="$(extract id < "$WORKDIR/resp.json")"
  if [ -n "$SBX_SAFE_ALLOW" ]; then
    CREATED_SANDBOXES+=("$SBX_SAFE_ALLOW")
    check_sandbox "allow_cidrs naming the host" "$SBX_SAFE_ALLOW"
  fi

  kill "$LISTENER_PID" 2>/dev/null
  wait "$LISTENER_PID" 2>/dev/null
fi
