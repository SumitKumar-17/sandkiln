import assert from "node:assert/strict";
import { test } from "node:test";
import { parseCounts } from "../src/args.ts";
import { fitInGib, fitLine, planCounts, sandboxesPerGib } from "../src/density-math.ts";
import { parseCpuTicks, parseKbFields, parseMeminfo, sumMemory } from "../src/host.ts";

test("fitLine recovers an exact line and its intercept", () => {
  const line = fitLine([1, 4, 16, 32].map((x) => ({ x, y: 30 + 90 * x })));
  assert.ok(Math.abs(line.slope - 90) < 1e-9);
  assert.ok(Math.abs(line.intercept - 30) < 1e-9);
});

test("fitLine with one point is a line through the origin, and refuses what cannot be fitted", () => {
  assert.deepEqual(fitLine([{ x: 4, y: 400 }]), { slope: 100, intercept: 0 });
  assert.throws(() => fitLine([]), RangeError);
  assert.throws(() => fitLine([{ x: 0, y: 1 }]), RangeError);
  assert.throws(() => fitLine([{ x: 2, y: 1 }, { x: 2, y: 3 }]), RangeError);
});

test("sandboxesPerGib divides a GiB by the cost and tolerates a free sandbox", () => {
  assert.equal(sandboxesPerGib(128), 8);
  assert.equal(sandboxesPerGib(0), Infinity);
});

test("fitInGib counts by memory and reports the limit that binds first", () => {
  const roomy = { taps: 1000, addresses: 253, diskFreeMiB: null, diskMiBPerSandbox: 0 };
  assert.deepEqual(fitInGib(16, { slope: 100, intercept: 64 }, roomy), { count: 163, bindingLimit: "memory" });
  assert.deepEqual(fitInGib(64, { slope: 100, intercept: 0 }, roomy), { count: 253, bindingLimit: "addresses" });
  assert.deepEqual(fitInGib(64, { slope: 100, intercept: 0 }, { ...roomy, taps: 32 }), { count: 32, bindingLimit: "tap pool" });
  assert.deepEqual(fitInGib(64, { slope: 100, intercept: 0 }, { taps: null, addresses: 253, diskFreeMiB: 1000, diskMiBPerSandbox: 100 }), { count: 10, bindingLimit: "disk" });
});

test("planCounts skips what the taps, addresses or memory cannot take and says why", () => {
  const plan = planCounts([1, 4, 16, 32, 64], { freeTaps: 32, freeAddresses: 40, availableMiB: 8000, estimateMiBPerSandbox: 150 });
  assert.deepEqual(plan.counts, [1, 4, 16]);
  assert.deepEqual(plan.skipped.map((s) => s.count), [32, 64]);
  assert.match(plan.skipped[0]?.reason ?? "", /memory: 32 x 150 MiB/);
  assert.match(plan.skipped[1]?.reason ?? "", /tap pool: only 32 free/);
  const short = planCounts([16, 32], { freeTaps: 100, freeAddresses: 20, availableMiB: 100000, estimateMiBPerSandbox: 150 });
  assert.deepEqual(short.counts, [16]);
  assert.match(short.skipped[0]?.reason ?? "", /addresses: only 20 free/);
  const tight = planCounts([16, 64], { freeTaps: 100, freeAddresses: 100, availableMiB: 5000, estimateMiBPerSandbox: 150 });
  assert.deepEqual(tight.counts, [16]);
  assert.match(tight.skipped[0]?.reason ?? "", /memory: 64 x 150 MiB is over 50% of the 5000 MiB available/);
});

const ROLLUP = `55d0a2c00000-7ffc5a1f3000 ---p 00000000 00:00 0                          [rollup]
Rss:              120000 kB
Pss:               98000 kB
Pss_Dirty:         70000 kB
Pss_Anon:          70000 kB
Pss_File:          27000 kB
Pss_Shmem:          1000 kB
Shared_Clean:      40000 kB
Private_Dirty:     70000 kB
`;

test("parseKbFields reads the kB fields and skips the header line", () => {
  const f = parseKbFields(ROLLUP);
  assert.equal(f.Pss_Anon, 70000);
  assert.equal(f.Pss_File, 27000);
  assert.equal(f.Rss, 120000);
});

test("sumMemory totals processes in MiB", () => {
  const m = sumMemory([{ Pss: 2048, Pss_Anon: 1024, Pss_File: 1024, Rss: 4096 }, { Pss: 2048, Pss_Anon: 2048, Rss: 2048 }]);
  assert.deepEqual(m, { processes: 2, pssMiB: 4, anonMiB: 3, fileMiB: 1, rssMiB: 6 });
});

test("parseMeminfo needs MemAvailable and Cached", () => {
  assert.deepEqual(parseMeminfo("MemTotal: 100 kB\nMemAvailable: 2048 kB\nCached: 1024 kB\n"), { availableMiB: 2, cachedMiB: 1 });
  assert.throws(() => parseMeminfo("MemTotal: 100 kB\n"), /no MemAvailable/);
});

test("parseCpuTicks counts fields from the last parenthesis, so a command name with spaces is safe", () => {
  const stat = "4242 (sandkilnd (x) y) S 1 4242 4242 0 -1 4194560 100 200 0 0 150 50 30 20 20 0 8 0 12345 1000 100 18446744073709551615";
  assert.deepEqual(parseCpuTicks(stat), { self: 200, children: 50 });
  assert.throws(() => parseCpuTicks("1 (a) S 1"), /unparseable/);
});

test("parseCounts wants ascending positive whole numbers", () => {
  assert.deepEqual(parseCounts("1,4, 16"), [1, 4, 16]);
  assert.throws(() => parseCounts("4,4"), /ascending/);
  assert.throws(() => parseCounts("1,0"), /positive/);
  assert.throws(() => parseCounts("a"), /positive/);
});
