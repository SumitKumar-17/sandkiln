import { test } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { Sandbox, SandkilnApiError, SandkilnSandboxLimitError, getStatus } from "../dist/index.js";

/** A daemon stand-in that records the last request body and replies with `reply`. */
async function fakeDaemon(reply) {
  const seen = { body: undefined };
  const server = http.createServer((req, res) => {
    let raw = "";
    req.on("data", (c) => (raw += c));
    req.on("end", () => {
      seen.body = raw === "" ? undefined : JSON.parse(raw);
      res.writeHead(reply.status, { "content-type": "application/json" });
      res.end(JSON.stringify(reply.body));
    });
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  return { seen, baseUrl: `http://127.0.0.1:${server.address().port}`, close: () => server.close() };
}

const LIMIT = "sandbox limit reached: 2 running and 0 starting of max_sandboxes = 2; stop or destroy a sandbox and retry, or raise SANDKILN_MAX_SANDBOXES";

test("the daemon's sandbox-limit 429 is a typed error that is still a SandkilnApiError", async () => {
  const d = await fakeDaemon({ status: 429, body: { error: LIMIT } });
  try {
    await assert.rejects(Sandbox.create({ baseUrl: d.baseUrl }), (err) => {
      assert.ok(err instanceof SandkilnSandboxLimitError);
      assert.ok(err instanceof SandkilnApiError);
      assert.equal(err.status, 429);
      assert.match(err.message, /max_sandboxes = 2/);
      return true;
    });
  } finally { d.close(); }
});

test("any other 429, such as a proxy's rate limit, stays a plain SandkilnApiError", async () => {
  const d = await fakeDaemon({ status: 429, body: { error: "slow down" } });
  try {
    await assert.rejects(Sandbox.create({ baseUrl: d.baseUrl }), (err) => {
      assert.ok(err instanceof SandkilnApiError);
      assert.equal(err instanceof SandkilnSandboxLimitError, false);
      return true;
    });
  } finally { d.close(); }
});

test("maxLifetimeSecs is sent as max_lifetime_secs by create and getOrCreate, and omitted when unset", async () => {
  const d = await fakeDaemon({ status: 200, body: { id: "abc", created: true } });
  try {
    await Sandbox.create({ baseUrl: d.baseUrl, maxLifetimeSecs: 90 });
    assert.equal(d.seen.body.max_lifetime_secs, 90);
    await Sandbox.getOrCreate({ baseUrl: d.baseUrl, name: "n", maxLifetimeSecs: 30 });
    assert.equal(d.seen.body.max_lifetime_secs, 30);
    await Sandbox.create({ baseUrl: d.baseUrl });
    assert.equal(d.seen.body, undefined);
  } finally { d.close(); }
});

test("getStatus passes the Firecracker release through and tolerates its absence", async () => {
  const base = {
    version: "0", uptime_secs: 1, auth_enabled: false, jailer_enabled: false,
    counts: { sandboxes: 0, held_snapshots: 0, retired_checkpoints: 0, pools: 0, pool_warm_ready: 0 },
    tap_pool: { size: 4, free: 4 }, sandboxes_created_total: 0, rootfs_clones: { reflink: 0, copy: 0 }, disk: [], warnings: [],
  };
  for (const [wire, expected] of [["v1.18.0", "v1.18.0"], [null, undefined], [undefined, undefined]]) {
    const d = await fakeDaemon({ status: 200, body: { ...base, firecracker_version: wire } });
    try {
      assert.equal((await getStatus({ baseUrl: d.baseUrl })).firecrackerVersion, expected);
    } finally { d.close(); }
  }
});

test("getStatus reports the limits, leaving unlimited fields undefined and tolerating older daemons", async () => {
  const base = {
    version: "0", uptime_secs: 1, auth_enabled: false, jailer_enabled: false,
    counts: { sandboxes: 1, held_snapshots: 0, retired_checkpoints: 0, pools: 0, pool_warm_ready: 0 },
    tap_pool: { size: 4, free: 3 }, sandboxes_created_total: 1, rootfs_clones: { reflink: 0, copy: 0 }, disk: [], warnings: [],
  };
  const limited = await fakeDaemon({ status: 200, body: { ...base, limits: { max_sandboxes: 8, max_sandbox_lifetime_secs: null } } });
  try {
    const s = await getStatus({ baseUrl: limited.baseUrl });
    assert.deepEqual(s.limits, { maxSandboxes: 8, maxSandboxLifetimeSecs: undefined });
  } finally { limited.close(); }
  const older = await fakeDaemon({ status: 200, body: base });
  try {
    assert.equal((await getStatus({ baseUrl: older.baseUrl })).limits, undefined);
  } finally { older.close(); }
});
