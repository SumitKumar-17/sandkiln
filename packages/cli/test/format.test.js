import { test } from "node:test";
import assert from "node:assert/strict";
import { InvalidArgumentError } from "commander";
import {
  accumulate,
  execTimeoutReport,
  formatDirEntryList,
  formatDriveList,
  formatExecStreamList,
  formatKillResult,
  formatImageList,
  formatMountList,
  formatPoolList,
  formatSandboxList,
  formatSnapshotList,
  parseDriveAttachment,
  parseEnvVar,
  parseNonNegativeInt,
  parseOctalMode,
  parseTag,
} from "../dist/format.js";

test("parseTag splits on the first = and accumulates into the previous object", () => {
  const acc = parseTag("env=prod", {});
  assert.deepEqual(acc, { env: "prod" });

  parseTag("owner=a=b", acc);
  assert.deepEqual(acc, { env: "prod", owner: "a=b" });
});

test("parseTag rejects a value with no = with a commander InvalidArgumentError", () => {
  // Must be commander's InvalidArgumentError, not a plain Error — that's
  // the type commander recognizes to print a clean `error: ...` message
  // instead of letting the exception escape as a raw stack trace.
  assert.throws(() => parseTag("noequals", {}), (err) => {
    assert.ok(err instanceof InvalidArgumentError);
    assert.match(err.message, /--tag expects key=value, got: noequals/);
    return true;
  });
});

test("parseTag treats a leading = as an empty key", () => {
  const acc = parseTag("=value", {});
  assert.deepEqual(acc, { "": "value" });
});

test("parseEnvVar splits on the first = and accumulates into the previous object", () => {
  const acc = parseEnvVar("NODE_ENV=production", {});
  assert.deepEqual(acc, { NODE_ENV: "production" });

  parseEnvVar("CONN=user=pass", acc);
  assert.deepEqual(acc, { NODE_ENV: "production", CONN: "user=pass" });
});

test("parseEnvVar rejects a value with no = with a commander InvalidArgumentError, naming --env not --tag", () => {
  assert.throws(() => parseEnvVar("noequals", {}), (err) => {
    assert.ok(err instanceof InvalidArgumentError);
    assert.match(err.message, /--env expects key=value, got: noequals/);
    return true;
  });
});

test("formatSandboxList reports an empty list distinctly", () => {
  assert.equal(formatSandboxList([]), "no sandboxes\n");
});

test("formatSandboxList renders id, ISO timestamp, name, and comma-joined tags per line", () => {
  const sandboxes = [
    {
      id: "sb-1",
      createdAt: new Date("2026-01-01T00:00:00.000Z"),
      tags: { env: "prod", owner: "sumit" },
      name: "web-server",
    },
    { id: "sb-2", createdAt: new Date("2026-01-02T00:00:00.000Z"), tags: {} },
  ];
  assert.equal(
    formatSandboxList(sandboxes),
    "sb-1  2026-01-01T00:00:00.000Z  web-server  env=prod,owner=sumit\n" + "sb-2  2026-01-02T00:00:00.000Z  -  \n",
  );
});

test("formatSandboxList shows a dash for an unnamed sandbox", () => {
  const sandboxes = [{ id: "sb-3", createdAt: new Date("2026-01-03T00:00:00.000Z"), tags: {} }];
  assert.equal(formatSandboxList(sandboxes), "sb-3  2026-01-03T00:00:00.000Z  -  \n");
});

test("formatSnapshotList reports an empty list distinctly", () => {
  assert.equal(formatSnapshotList([]), "no snapshots\n");
});

test("formatSnapshotList renders id, source sandbox id, timestamp, and tags per line", () => {
  const snapshots = [
    {
      id: "snap-1",
      sourceSandboxId: "sb-1",
      createdAt: new Date("2026-01-01T00:00:00.000Z"),
      tags: { env: "prod" },
      forkedInto: null,
    },
  ];
  assert.equal(formatSnapshotList(snapshots), "snap-1  source=sb-1  2026-01-01T00:00:00.000Z  env=prod\n");
});

test("formatSnapshotList appends forked_into only when a live fork exists", () => {
  const snapshots = [
    { id: "snap-1", sourceSandboxId: "sb-1", createdAt: new Date("2026-01-01T00:00:00.000Z"), tags: {}, forkedInto: "sb-2" },
  ];
  assert.equal(formatSnapshotList(snapshots), "snap-1  source=sb-1  2026-01-01T00:00:00.000Z    forked_into=sb-2\n");
});

test("formatImageList reports an empty list distinctly", () => {
  assert.equal(formatImageList([]), "no images\n");
});

test("formatImageList renders id, size, ISO timestamp, and in-use holder (or 'not in use') per line", () => {
  const images = [
    {
      id: "python-3.12-custom",
      sizeMib: 2048,
      createdAt: new Date("2026-01-01T00:00:00.000Z"),
      inUseBy: "sandbox sb-1",
      guestAgentVerified: false,
      verificationHint: "...",
    },
    {
      id: "node-lts-custom",
      sizeMib: 1024,
      createdAt: new Date("2026-01-02T00:00:00.000Z"),
      inUseBy: null,
      guestAgentVerified: false,
      verificationHint: "...",
    },
  ];
  assert.equal(
    formatImageList(images),
    "python-3.12-custom  2048MiB  2026-01-01T00:00:00.000Z  sandbox sb-1\n" +
      "node-lts-custom  1024MiB  2026-01-02T00:00:00.000Z  not in use\n",
  );
});

test("parseDriveAttachment accumulates a bare id as a read-write attachment", () => {
  const acc = parseDriveAttachment("drv-1", []);
  assert.deepEqual(acc, [{ id: "drv-1" }]);

  parseDriveAttachment("drv-2", acc);
  assert.deepEqual(acc, [{ id: "drv-1" }, { id: "drv-2" }]);
});

test("parseDriveAttachment treats a :ro suffix as a read-only attachment", () => {
  const acc = parseDriveAttachment("drv-1:ro", []);
  assert.deepEqual(acc, [{ id: "drv-1", readOnly: true }]);
});

test("parseDriveAttachment rejects any suffix other than :ro", () => {
  assert.throws(() => parseDriveAttachment("drv-1:rw", []), (err) => {
    assert.ok(err instanceof InvalidArgumentError);
    assert.match(err.message, /--drive expects <id> or <id>:ro, got: drv-1:rw/);
    return true;
  });
});

test("formatDriveList reports an empty list distinctly", () => {
  assert.equal(formatDriveList([]), "no drives\n");
});

test("formatDriveList renders id, size, timestamp, and comma-joined holders per line", () => {
  const drives = [
    {
      id: "drv-1",
      sizeMib: 64,
      createdAt: new Date("2026-01-01T00:00:00.000Z"),
      attachedTo: [{ holder: "sandbox sb-1", readOnly: false }],
    },
    {
      id: "drv-2",
      sizeMib: 128,
      createdAt: new Date("2026-01-02T00:00:00.000Z"),
      attachedTo: [],
    },
    {
      id: "drv-3",
      sizeMib: 256,
      createdAt: new Date("2026-01-03T00:00:00.000Z"),
      attachedTo: [
        { holder: "sandbox sb-2", readOnly: true },
        { holder: "sandbox sb-3", readOnly: true },
      ],
    },
  ];
  assert.equal(
    formatDriveList(drives),
    "drv-1  64MiB  2026-01-01T00:00:00.000Z  sandbox sb-1\n" +
      "drv-2  128MiB  2026-01-02T00:00:00.000Z  not attached\n" +
      "drv-3  256MiB  2026-01-03T00:00:00.000Z  sandbox sb-2:ro,sandbox sb-3:ro\n",
  );
});

test("accumulate appends each value onto the previous array, in order", () => {
  let acc = accumulate("10.0.0.0/8", []);
  acc = accumulate("192.168.0.0/16", acc);
  assert.deepEqual(acc, ["10.0.0.0/8", "192.168.0.0/16"]);
});

test("formatMountList reports an empty list distinctly", () => {
  assert.equal(formatMountList([]), "no mounts\n");
});

test("formatMountList renders id, bucket@endpoint, mount path, and a (ro) suffix when read-only", () => {
  const mounts = [
    { id: "mnt-1", bucket: "my-bucket", endpoint: "https://s3.example.com", mountPath: "/mnt/data", readOnly: false },
    { id: "mnt-2", bucket: "other-bucket", endpoint: "https://s3.example.com", mountPath: "/mnt/ro", readOnly: true },
  ];
  assert.equal(
    formatMountList(mounts),
    "mnt-1  my-bucket@https://s3.example.com -> /mnt/data\n" + "mnt-2  other-bucket@https://s3.example.com -> /mnt/ro (ro)\n",
  );
});

test("formatPoolList reports an empty list distinctly", () => {
  assert.equal(formatPoolList([]), "no pools\n");
});

test("formatPoolList renders id, image, resources, warm/target counts, and claimed count per line", () => {
  const pools = [
    { id: "pool-1", imageId: null, vcpuCount: 2, memSizeMib: 512, warmCount: 2, maxCount: null, warmReady: 1, claimed: 0 },
    { id: "pool-2", imageId: "img-1", vcpuCount: 4, memSizeMib: 1024, warmCount: 1, maxCount: 3, warmReady: 0, claimed: 2 },
  ];
  assert.equal(
    formatPoolList(pools),
    "pool-1  -  2vcpu/512MiB  warm 1/2  claimed 0\n" + "pool-2  img-1  4vcpu/1024MiB  warm 0/1  claimed 2/3\n",
  );
});

test("formatExecStreamList reports an empty list distinctly", () => {
  assert.equal(formatExecStreamList([]), "no exec-stream sessions\n");
});

test("formatExecStreamList renders id, timestamp, status, and the full command per line", () => {
  const sessions = [
    { id: "s1", command: "sh", args: ["-c", "sleep 5"], startedAt: new Date("2026-01-01T00:00:00.000Z"), exitCode: null },
    { id: "s2", command: "echo", args: ["hi"], startedAt: new Date("2026-01-01T00:00:05.000Z"), exitCode: 0 },
  ];
  assert.equal(
    formatExecStreamList(sessions),
    "s1  2026-01-01T00:00:00.000Z  running  sh -c sleep 5\n" + "s2  2026-01-01T00:00:05.000Z  exited 0  echo hi\n",
  );
});

test("formatExecStreamList marks a session the guest killed for its timeout", () => {
  const sessions = [{ id: "s1", command: "sleep", args: ["60"], startedAt: new Date("2026-01-01T00:00:00.000Z"), exitCode: 143, timedOut: true }];
  assert.equal(formatExecStreamList(sessions), "s1  2026-01-01T00:00:00.000Z  exited 143 (timed out)  sleep 60\n");
});

test("formatKillResult says what was sent and how the session ended", () => {
  const base = { signal: "term", signaled: true, escalated: false, exited: true, exitCode: 143, timedOut: false };
  assert.equal(formatKillResult("s1", base), "session s1: sent SIGTERM, exited with code 143\n");
  assert.equal(
    formatKillResult("s1", { ...base, signal: "term", escalated: true, exitCode: 137 }),
    "session s1: SIGTERM ignored, escalated to SIGKILL, exited with code 137\n",
  );
  assert.equal(formatKillResult("s1", { ...base, signal: "kill", exited: false, exitCode: null }), "session s1: sent SIGKILL, still running (not seen to exit)\n");
  assert.equal(formatKillResult("s1", { ...base, signaled: false, exitCode: 0 }), "session s1 had already exited with code 0\n");
});

test("parseOctalMode parses 1-4 octal digits as an octal number", () => {
  assert.equal(parseOctalMode("644"), 0o644);
  assert.equal(parseOctalMode("0"), 0);
  assert.equal(parseOctalMode("7777"), 0o7777);
});

test("parseOctalMode rejects non-octal digits or the wrong length", () => {
  assert.throws(() => parseOctalMode("888"), (err) => {
    assert.ok(err instanceof InvalidArgumentError);
    assert.match(err.message, /<mode> expects 1-4 octal digits \(e\.g\. 644\), got: 888/);
    return true;
  });
  assert.throws(() => parseOctalMode("77777"), InvalidArgumentError);
  assert.throws(() => parseOctalMode("0o644"), InvalidArgumentError);
});

test("parseNonNegativeInt accepts 0, unlike parsePositiveInt", () => {
  assert.equal(parseNonNegativeInt("<size>")("0"), 0);
  assert.equal(parseNonNegativeInt("<size>")("1024"), 1024);
});

test("parseNonNegativeInt rejects negative numbers and non-integers", () => {
  assert.throws(() => parseNonNegativeInt("<size>")("-1"), (err) => {
    assert.ok(err instanceof InvalidArgumentError);
    assert.match(err.message, /<size> expects a non-negative whole number, got: -1/);
    return true;
  });
  assert.throws(() => parseNonNegativeInt("<size>")("1.5"), InvalidArgumentError);
});

test("formatDirEntryList reports an empty directory distinctly", () => {
  assert.equal(formatDirEntryList([]), "empty directory\n");
});

test("formatDirEntryList renders kind+mode, size, mtime, and name per line", () => {
  const entries = [
    { name: "a.txt", isDir: false, isSymlink: false, size: 12, mode: 0o644, mtime: new Date("2026-01-01T00:00:00.000Z") },
    { name: "sub", isDir: true, isSymlink: false, size: 4096, mode: 0o755, mtime: new Date("2026-01-02T00:00:00.000Z") },
    { name: "link", isDir: false, isSymlink: true, size: 5, mode: 0o777, mtime: new Date("2026-01-03T00:00:00.000Z") },
  ];
  assert.equal(
    formatDirEntryList(entries),
    "-644  12  2026-01-01T00:00:00.000Z  a.txt\n" +
      "d755  4096  2026-01-02T00:00:00.000Z  sub\n" +
      "l777  5  2026-01-03T00:00:00.000Z  link\n",
  );
});

import { formatStatus } from "../dist/format.js";

test("formatStatus shows the sandbox and lifetime limits only when one is set", () => {
  const base = {
    version: "0.0.1", uptimeSecs: 1, authEnabled: true, jailerEnabled: false,
    counts: { sandboxes: 3, heldSnapshots: 0, retiredCheckpoints: 0, pools: 0, poolWarmReady: 0 },
    tapPool: { size: 32, free: 29 }, sandboxesCreatedTotal: 3, rootfsClones: { reflink: 3, copy: 0 }, disk: [], warnings: [],
  };
  assert.doesNotMatch(formatStatus(base), /limits/);
  assert.doesNotMatch(formatStatus({ ...base, limits: {} }), /limits/);
  assert.match(formatStatus({ ...base, limits: { maxSandboxes: 8 } }), /limits {6}3\/8 sandboxes, lifetime unlimited/);
  assert.match(formatStatus({ ...base, limits: { maxSandboxLifetimeSecs: 3600 } }), /limits {6}sandboxes unlimited, lifetime 1h/);
});

test("formatStatus names the Firecracker release when the daemon reports it", () => {
  const out = formatStatus({
    version: "0.0.1", firecrackerVersion: "v1.18.0", uptimeSecs: 1, authEnabled: true, jailerEnabled: false,
    counts: { sandboxes: 0, heldSnapshots: 0, retiredCheckpoints: 0, pools: 0, poolWarmReady: 0 },
    tapPool: { size: 1, free: 1 }, sandboxesCreatedTotal: 0, rootfsClones: { reflink: 0, copy: 0 }, disk: [], warnings: [],
  });
  assert.match(out, /^sandkilnd 0\.0\.1 {2}firecracker v1\.18\.0 {2}up /);
});

test("formatStatus prints counts, disk and warnings", () => {
  const out = formatStatus({
    version: "0.0.1",
    uptimeSecs: 3700,
    authEnabled: false,
    jailerEnabled: false,
    counts: { sandboxes: 2, heldSnapshots: 1, retiredCheckpoints: 0, pools: 1, poolWarmReady: 1 },
    tapPool: { size: 32, free: 30, inUse: 2 },
    ipPool: { size: 253, free: 250, heldBySnapshots: 1 },
    sandboxesCreatedTotal: 7,
    rootfsClones: { reflink: 7, copy: 0 },
    disk: [{ path: "/s", totalBytes: 100 * 1024 ** 3, freeBytes: 50 * 1024 ** 3 }],
    warnings: ["open auth"],
  });
  assert.match(out, /up 1h 1m/);
  assert.doesNotMatch(out, /firecracker/);
  assert.match(out, /tap devices 30\/32 free/);
  assert.match(out, /guest IPs {4}250\/253 free, 1 held by snapshots/);
  assert.match(out, /50\.0 GiB free of 100\.0 GiB/);
  assert.match(out, /warning: open auth/);
});

import { exitCodeFor, formatOutcomes, runChecks } from "../dist/doctor.js";

test("runChecks times checks, turns throws into failures and stops after a blocking failure", async () => {
  let t = 0;
  const now = () => (t += 5);
  const ran = [];
  const outcomes = await runChecks(
    [
      { name: "a", run: async () => (ran.push("a"), { level: "ok", detail: "fine" }) },
      { name: "b", blocking: true, run: async () => { throw new Error("boom"); } },
      { name: "c", run: async () => (ran.push("c"), { level: "ok", detail: "never" }) },
    ],
    now,
  );
  assert.deepEqual(ran, ["a"]);
  assert.equal(outcomes.length, 2);
  assert.equal(outcomes[1].level, "fail");
  assert.equal(outcomes[1].detail, "boom");
  assert.equal(outcomes[0].ms, 5);
  assert.equal(exitCodeFor(outcomes), 1);
  assert.match(formatOutcomes(outcomes), /FAIL {2}b {2}boom/);
});

test("a non-blocking failure does not stop the run and warnings alone exit 2", async () => {
  const outcomes = await runChecks([
    { name: "x", run: async () => ({ level: "warn", detail: "w" }) },
    { name: "y", run: async () => ({ level: "ok", detail: "ok" }) },
  ]);
  assert.equal(outcomes.length, 2);
  assert.equal(exitCodeFor(outcomes), 2);
  assert.equal(exitCodeFor([{ name: "z", level: "ok", detail: "", ms: 0 }]), 0);
});

test("execTimeoutReport keeps the partial output and exits 124 like coreutils timeout", () => {
  const report = execTimeoutReport({ stdout: "partial\n", stderr: "warn\n", timeoutSeconds: 3 });
  assert.equal(report.exitCode, 124);
  assert.equal(report.stdout, "partial\n");
  assert.equal(report.stderr, "warn\nkiln: command timed out after 3s and was killed\n");
});
