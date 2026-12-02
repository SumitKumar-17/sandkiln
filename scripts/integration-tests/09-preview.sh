section "dev server preview"
status="$(req POST /sandboxes '{"tags":{"suite":"integration","case":"preview"}}')"
assert_status "create sandbox for preview test" 200 "$status"
SBXP="$(extract id < "$WORKDIR/resp.json")"
if [ -z "$SBXP" ]; then
  fail "create sandbox for preview test returned no id — aborting preview checks"
else
  CREATED_SANDBOXES+=("$SBXP")

  # A real dev server, backgrounded and detached from the exec call's own
  # stdout/stderr pipes (redirected to a log file instead) so `sh -c`
  # exits immediately once the server has forked, rather than blocking on
  # a pipe the backgrounded process would otherwise still be holding open.
  status="$(req POST "/sandboxes/$SBXP/exec" '{"command":"sh","args":["-c","cd /tmp && python3 -m http.server 8123 </dev/null >/tmp/preview-server.log 2>&1 & sleep 1"]}')"
  assert_status "start a dev server inside the sandbox" 200 "$status"

  status="$(req GET "/sandboxes/$SBXP/preview/8123/")"
  assert_status "preview proxies a real HTTP response from the guest" 200 "$status"
  assert_contains "preview response body is the guest server's own content" "$(cat "$WORKDIR/resp.json")" "Directory listing for /"

  status="$(req GET "/sandboxes/not-a-real-id/preview/8123/")"
  assert_status "preview against a nonexistent sandbox is 404" 404 "$status"

  status="$(req GET "/sandboxes/$SBXP/preview/59999/")"
  assert_status "preview against a port nothing is listening on is 502" 502 "$status"

  # Signed preview URLs: the master token is no longer a credential in a URL.
  status="$(req POST "/sandboxes/$SBXP/preview-url" '{"port":0}')"
  assert_status "minting a preview signature for port 0 is rejected" 400 "$status"
  status="$(req POST "/sandboxes/$SBXP/preview-url" '{"port":8123,"ttl_secs":0}')"
  assert_status "a ttl of 0 is rejected" 400 "$status"
  status="$(req POST "/sandboxes/$SBXP/preview-url" '{"port":8123,"ttl_secs":86401}')"
  assert_status "a ttl past 24 hours is rejected" 400 "$status"
  status="$(req POST "/sandboxes/not-a-real-id/preview-url" '{"port":8123}')"
  assert_status "minting for a nonexistent sandbox is 404" 404 "$status"

  status="$(req POST "/sandboxes/$SBXP/preview-url" '{"port":8123}')"
  assert_status "mint a preview signature" 200 "$status"
  SIG="$(extract signature < "$WORKDIR/resp.json")"

  if [ -n "$AUTH_TOKEN" ]; then
    [ -n "$SIG" ] && pass "with auth enabled the daemon returns a signature" || fail "no signature returned with auth enabled"
    assert_not_contains "the signature does not contain the auth token" "$SIG" "$AUTH_TOKEN"

    preview() { curl -s -o "$WORKDIR/resp.json" -w '%{http_code}' "$BASE_URL/sandboxes/$SBXP/preview/${1}"; }
    assert_status "preview with no credential at all is rejected" 401 "$(preview 8123/)"
    assert_status "the master token as ?token= is no longer accepted" 401 "$(preview "8123/?token=$AUTH_TOKEN")"
    assert_status "preview accepts the signed URL (no Authorization header)" 200 "$(preview "8123/?sk_sig=$SIG")"
    assert_status "the Authorization header still works for programmatic callers" 200 \
      "$(curl -s -o "$WORKDIR/resp.json" -w '%{http_code}' -H "Authorization: Bearer $AUTH_TOKEN" "$BASE_URL/sandboxes/$SBXP/preview/8123/")"

    last_char="${SIG: -1}"
    swap="0"; [ "$last_char" = 0 ] && swap="1"
    assert_status "a tampered signature is rejected" 401 "$(preview "8123/?sk_sig=${SIG%?}$swap")"
    exp="${SIG%%.*}"
    assert_status "a signature with a later expiry grafted on is rejected" 401 "$(preview "8123/?sk_sig=$((exp + 100000)).${SIG#*.}")"

    status="$(req POST "/sandboxes/$SBXP/preview-url" '{"port":9999}')"
    OTHER_PORT_SIG="$(extract signature < "$WORKDIR/resp.json")"
    assert_status "a signature for another port does not open this port" 401 "$(preview "8123/?sk_sig=$OTHER_PORT_SIG")"

    status="$(req POST /sandboxes '{"tags":{"suite":"integration","case":"preview-other"}}')"
    SBXP2="$(extract id < "$WORKDIR/resp.json")"
    if [ -n "$SBXP2" ]; then
      CREATED_SANDBOXES+=("$SBXP2")
      status="$(req POST "/sandboxes/$SBXP2/preview-url" '{"port":8123}')"
      OTHER_SBX_SIG="$(extract signature < "$WORKDIR/resp.json")"
      assert_status "a signature for another sandbox does not open this one" 401 "$(preview "8123/?sk_sig=$OTHER_SBX_SIG")"
      req DELETE "/sandboxes/$SBXP2?keep=false" >/dev/null
      CREATED_SANDBOXES=("${CREATED_SANDBOXES[@]/$SBXP2}")
    fi

    status="$(req POST "/sandboxes/$SBXP/preview-url" '{"port":8123,"ttl_secs":1}')"
    SHORT_SIG="$(extract signature < "$WORKDIR/resp.json")"
    sleep 2
    assert_status "an expired signature is rejected" 401 "$(preview "8123/?sk_sig=$SHORT_SIG")"

    # The guest runs untrusted code and must not see the signature, while its own query parameters pass through.
    preview "8123/?mine=1&token=devserver-own&sk_sig=$SIG" >/dev/null
    status="$(req POST "/sandboxes/$SBXP/exec" '{"command":"cat","args":["/tmp/preview-server.log"]}')"
    guest_log="$(cat "$WORKDIR/resp.json")"
    assert_contains "the dev server saw its own query parameters" "$guest_log" "mine=1"
    assert_contains "including a token parameter of its own" "$guest_log" "token=devserver-own"
    assert_not_contains "the guest never saw the signature" "$guest_log" "sk_sig"
  else
    [ -z "$SIG" ] && pass "without daemon auth there is nothing to sign" || fail "a signature was returned without daemon auth"
    echo "  skip - SANDKILN_AUTH_TOKEN not set, preview signature checks skipped (run the suite against a daemon with auth)"
  fi

  status="$(req DELETE "/sandboxes/$SBXP?keep=false")"
  assert_status "stop the preview sandbox" 204 "$status"
  CREATED_SANDBOXES=("${CREATED_SANDBOXES[@]/$SBXP}")
fi
