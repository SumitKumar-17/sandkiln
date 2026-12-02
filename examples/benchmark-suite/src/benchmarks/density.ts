import { statfsSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { Pool, Sandbox } from "sandkiln";
import { type Benchmark, type BenchContext, sleep, timed } from "../context.ts";
import { type Fit, type Line, fitInGib, fitLine, planCounts, sandboxesPerGib } from "../density-math.ts";
import { daemonCpuSeconds, diskUsage, findDaemonPid, firecrackerChildren, measureProcesses, readMeminfo } from "../host.ts";
import { getStatus } from "../status.ts";
import { churnedSandboxes, coldSandboxes, resumedSandboxes, suspendedSandboxes } from "./density-states.ts";

type LiveState = "cold" | "churned" | "resumed";

/** One state at one count, measured after the settle wait. Totals are over every VM process. */
interface Row {
  state: LiveState | "suspended";
  round: number;
  count: number;
  processes: number;
  pssMiB: number;
  anonMiB: number;
  fileMiB: number;
  rssMiB: number;
  /** Change in the host's `MemAvailable` and `Cached` over the state; noisy on a shared machine. */
  memAvailableDeltaMiB: number;
  cachedDeltaMiB: number;
}

/** Declared memory of the default shape, the most a sandbox can cost before sharing. Used as the
 * guess for how much the next count will need until a measurement replaces it. */
const FIRST_ESTIMATE_MIB = 160;
const FIT_GIB = [8, 16, 32, 64];
const POOL_COUNT_CAP = 16;

async function waitIdle(ctx: BenchContext, daemonPid: number): Promise<void> {
  const deadline = Date.now() + 90_000;
  for (;;) {
    const status = await getStatus(ctx.connection);
    if (status.counts.sandboxes === 0 && firecrackerChildren(daemonPid).length === 0) return;
    if (Date.now() > deadline) throw new Error("the daemon did not return to zero sandboxes and zero VM processes within 90 s");
    await sleep(500);
  }
}

export const densityBenchmark: Benchmark = {
  name: "density",
  optIn: true,
  description: "memory per idle sandbox (cold, after churn, resumed), disk of suspended ones, cost of a warm pool entry; needs the daemon's host and its default pool off",
  async run(ctx) {
    const counts = ctx.options.densityCounts ?? [1, 4, 16, 32, 64];
    const settleMs = (ctx.options.settleSecs ?? 30) * 1000;
    const rounds = ctx.options.densityRounds ?? 3;

    const status = await getStatus(ctx.connection);
    if ((status.counts.pools ?? 0) > 0) {
      throw new Error("the daemon has a pool configured, so a create would resume a warm instance instead of cold booting. Start it with SANDKILN_DEFAULT_WARM_COUNT=0 and delete other pools.");
    }
    const daemonPid = ctx.daemonPid ?? findDaemonPid();
    if (firecrackerChildren(daemonPid).length > 0) throw new Error("the daemon already runs VM processes; density needs an idle daemon");
    const stateDir = status.disk?.[0]?.path;
    if (stateDir === undefined) throw new Error("the daemon's /status has no disk section; it is too old for the density scenario");
    const rootfsDir = status.disk?.at(-1)?.path ?? stateDir;
    const snapshotsRoot = join(stateDir, "snapshots");

    const rows: Row[] = [];
    const skipped: { state: string; count: number; reason: string }[] = [];
    const estimate: Record<string, number> = { cold: FIRST_ESTIMATE_MIB, churned: FIRST_ESTIMATE_MIB, resumed: FIRST_ESTIMATE_MIB };

    /** Whether this host can take `count` sandboxes of `state` now; says why not when it cannot. */
    const admit = async (state: string, count: number, holdsTaps = true): Promise<boolean> => {
      const s = await getStatus(ctx.connection);
      const plan = planCounts(
        [count],
        {
          freeTaps: holdsTaps ? (s.tap_pool?.free ?? Infinity) : Infinity,
          freeAddresses: s.ip_pool?.free ?? Infinity,
          availableMiB: readMeminfo().availableMiB,
          // Suspended sandboxes are created a batch at a time, so only a batch is ever resident.
          estimateMiBPerSandbox: holdsTaps ? (estimate[state] ?? FIRST_ESTIMATE_MIB) : (FIRST_ESTIMATE_MIB * 8) / count,
        },
        0.5,
      );
      for (const skip of plan.skipped) {
        if (!skipped.some((x) => x.state === state && x.count === skip.count)) skipped.push({ state, ...skip });
        console.error(`density: skipping ${state} at ${count}: ${skip.reason}`);
      }
      return plan.counts.length === 1;
    };

    const measureLive = async (state: LiveState, count: number, round: number, build: (c: BenchContext, n: number) => Promise<Sandbox[]>) => {
      if (!(await admit(state, count))) return;
      await waitIdle(ctx, daemonPid);
      const before = readMeminfo();
      try {
        await build(ctx, count);
        await sleep(settleMs);
        const pids = firecrackerChildren(daemonPid);
        const memory = measureProcesses(pids);
        const after = readMeminfo();
        rows.push({
          state,
          round,
          count,
          processes: memory.processes,
          pssMiB: memory.pssMiB,
          anonMiB: memory.anonMiB,
          fileMiB: memory.fileMiB,
          rssMiB: memory.rssMiB,
          memAvailableDeltaMiB: after.availableMiB - before.availableMiB,
          cachedDeltaMiB: after.cachedMiB - before.cachedMiB,
        });
        estimate[state] = Math.max(estimate[state] ?? 0, (memory.pssMiB / count) * 1.25);
        console.error(`density: ${state} n=${count} round ${round + 1}: ${(memory.pssMiB / count).toFixed(1)} MiB/sandbox (${(memory.anonMiB / count).toFixed(1)} private)`);
      } finally {
        await ctx.cleanup();
        await waitIdle(ctx, daemonPid);
      }
    };

    for (let round = 0; round < rounds; round++) {
      // Alternate the order so a drift in the machine does not favour one state.
      const order: [LiveState, typeof coldSandboxes][] =
        round % 2 === 0 ? [["cold", coldSandboxes], ["resumed", resumedSandboxes]] : [["resumed", resumedSandboxes], ["cold", coldSandboxes]];
      for (const count of counts) {
        for (const [state, build] of order) await measureLive(state, count, round, build);
        if (round === 0) await measureLive("churned", count, round, churnedSandboxes);
      }
    }

    await measureSuspended(ctx, counts, snapshotsRoot, daemonPid, settleMs, rows, admit);
    const pool = await measurePool(ctx, counts, snapshotsRoot, rootfsDir, daemonPid, settleMs);

    recordFits(ctx, rows, status);
    ctx.details.density = { rows, skipped, poolEntries: pool, estimatesMiBPerSandbox: estimate, stateDir, rootfsDir };
  },
};

/** The state with zero RAM: snapshots on disk. Measured at each count, then woken. */
async function measureSuspended(
  ctx: BenchContext,
  counts: readonly number[],
  snapshotsRoot: string,
  daemonPid: number,
  settleMs: number,
  rows: Row[],
  admit: (state: string, count: number, holdsTaps?: boolean) => Promise<boolean>,
): Promise<void> {
  let woke = false;
  for (const count of counts) {
    if (!(await admit("suspended", count, false))) continue;
    await waitIdle(ctx, daemonPid);
    const before = readMeminfo();
    try {
      const snapshots = await suspendedSandboxes(ctx, count);
      await sleep(settleMs);
      const memory = measureProcesses(firecrackerChildren(daemonPid));
      const after = readMeminfo();
      const disk = snapshots.map((id) => diskUsage(join(snapshotsRoot, id)));
      const allocated = disk.reduce((a, d) => a + d.allocatedMiB, 0);
      rows.push({
        state: "suspended", round: 0, count, processes: memory.processes, pssMiB: memory.pssMiB, anonMiB: memory.anonMiB, fileMiB: memory.fileMiB,
        rssMiB: memory.rssMiB, memAvailableDeltaMiB: after.availableMiB - before.availableMiB, cachedDeltaMiB: after.cachedMiB - before.cachedMiB,
      });
      ctx.record("suspended_disk_mib_per_sandbox", allocated / count, "MiB");
      ctx.record("suspended_apparent_mib_per_sandbox", disk.reduce((a, d) => a + d.apparentMiB, 0) / count, "MiB");
      ctx.record("suspended_ram_mib", memory.pssMiB, "MiB");
      // Wake five, once: the snapshot files were just written, so the page cache is warm.
      if (!woke && (count >= 5 || count === counts.at(-1))) {
        woke = true;
        for (const id of snapshots.slice(0, 5)) {
          const wake = await timed(() => Sandbox.resume(id, ctx.connection));
          ctx.record("wake_call", wake.ms);
          ctx.record("wake_first_command", (await timed(() => wake.value.runCommand("true"))).ms);
        }
      }
    } finally {
      await ctx.cleanup();
      await waitIdle(ctx, daemonPid);
    }
  }
}

function newEntries(dir: string, before: Set<string>): string[] {
  return readdirSync(dir).filter((name) => !before.has(name));
}

/** What a warm pool entry costs while it waits: no process, so no RAM of its own, but a snapshot on
 * disk, a rootfs file, a guest address, and the CPU spent boot-and-snapshotting it. */
async function measurePool(
  ctx: BenchContext,
  counts: readonly number[],
  snapshotsRoot: string,
  rootfsDir: string,
  daemonPid: number,
  settleMs: number,
): Promise<unknown[]> {
  const out: unknown[] = [];
  const poolId = `${ctx.runTag}-pool`;
  const entryCounts = counts.filter((c) => c <= POOL_COUNT_CAP);
  for (const count of entryCounts) {
    const status = await getStatus(ctx.connection);
    if (count > (status.ip_pool?.free ?? Infinity) - 10) {
      console.error(`density: skipping a pool of ${count}: addresses are short`);
      continue;
    }
    await waitIdle(ctx, daemonPid);
    const snapsBefore = new Set(readdirSync(snapshotsRoot));
    const rootsBefore = new Set(readdirSync(rootfsDir));
    const cacheBefore = readMeminfo().cachedMiB;
    const rootfsFreeBefore = statfsSync(rootfsDir).bavail * statfsSync(rootfsDir).bsize;
    const cpuBefore = daemonCpuSeconds(daemonPid);
    try {
      await Pool.create(poolId, { ...ctx.connection, warmCount: count });
      const deadline = Date.now() + 60_000 + count * 15_000;
      for (;;) {
        const info = (await Pool.list(ctx.connection)).find((p) => p.id === poolId);
        if ((info?.warmReady ?? 0) >= count) break;
        if (Date.now() > deadline) throw new Error(`the pool of ${count} did not fill in time`);
        await sleep(500);
      }
      await waitIdle(ctx, daemonPid);
      const cpuSeconds = daemonCpuSeconds(daemonPid) - cpuBefore;
      await sleep(settleMs);
      const memory = measureProcesses(firecrackerChildren(daemonPid));
      const snaps = newEntries(snapshotsRoot, snapsBefore).map((n) => diskUsage(join(snapshotsRoot, n)));
      const roots = newEntries(rootfsDir, rootsBefore).map((n) => diskUsage(join(rootfsDir, n)));
      const rootfsFreeAfter = statfsSync(rootfsDir).bavail * statfsSync(rootfsDir).bsize;
      const sum = (list: { allocatedMiB: number; apparentMiB: number }[], key: "allocatedMiB" | "apparentMiB") => list.reduce((a, d) => a + d[key], 0);
      const entry = {
        count,
        snapshotDirs: snaps.length,
        rootfsFiles: roots.length,
        snapshotAllocatedMiBPerEntry: sum(snaps, "allocatedMiB") / count,
        snapshotApparentMiBPerEntry: sum(snaps, "apparentMiB") / count,
        rootfsAllocatedMiBPerEntry: sum(roots, "allocatedMiB") / count,
        rootfsApparentMiBPerEntry: sum(roots, "apparentMiB") / count,
        rootfsVolumeFreeDeltaMiBPerEntry: (rootfsFreeBefore - rootfsFreeAfter) / 1048576 / count,
        vmProcessesWhileIdle: memory.processes,
        ramMiB: memory.pssMiB,
        cachedGrowthMiBPerEntry: (readMeminfo().cachedMiB - cacheBefore) / count,
        refillCpuMsPerEntry: (cpuSeconds * 1000) / count,
      };
      out.push(entry);
      ctx.record("pool_entry_disk_mib", entry.snapshotAllocatedMiBPerEntry, "MiB");
      ctx.record("pool_entry_apparent_mib", entry.snapshotApparentMiBPerEntry, "MiB");
      ctx.record("pool_entry_rootfs_volume_mib", entry.rootfsVolumeFreeDeltaMiBPerEntry, "MiB");
      ctx.record("pool_entry_ram_mib", entry.ramMiB, "MiB");
      ctx.record("pool_entry_refill_cpu_ms", entry.refillCpuMsPerEntry);
      console.error(`density: pool of ${count}: ${entry.snapshotAllocatedMiBPerEntry.toFixed(1)} MiB on disk per entry (${entry.snapshotApparentMiBPerEntry.toFixed(0)} MiB apparent), ${entry.refillCpuMsPerEntry.toFixed(0)} ms CPU`);
    } finally {
      await Pool.delete(poolId, ctx.connection).catch(() => undefined);
      await ctx.cleanup();
      await waitIdle(ctx, daemonPid);
    }
  }
  return out;
}

/** Per round, a line through (count, total PSS) for each state: its slope is the host cost of one
 * more idle sandbox, its intercept what is shared by all of them. Each round is one sample, so the
 * three rounds give a spread. */
function recordFits(ctx: BenchContext, rows: readonly Row[], status: Awaited<ReturnType<typeof getStatus>>): void {
  const taps = status.tap_pool?.size ?? null;
  const addresses = status.ip_pool?.size ?? 253;
  const fits: Record<string, unknown> = {};
  const rounds = [...new Set(rows.map((r) => r.round))];
  const byState = (state: string) => ({ state, rows: rows.filter((r) => r.state === state) });
  for (const state of ["cold", "churned", "resumed"] as const) {
    const { rows: stateRows } = byState(state);
    for (const round of rounds) {
      const points = stateRows.filter((r) => r.round === round && r.processes === r.count);
      if (points.length === 0) continue;
      const pss: Line = fitLine(points.map((r) => ({ x: r.count, y: r.pssMiB })));
      const anon: Line = fitLine(points.map((r) => ({ x: r.count, y: r.anonMiB })));
      ctx.record(`idle_pss_mib_per_sandbox_${state}`, pss.slope, "MiB");
      ctx.record(`idle_private_mib_per_sandbox_${state}`, anon.slope, "MiB");
      ctx.record(`fixed_pss_mib_${state}`, pss.intercept, "MiB");
      ctx.record(`sandboxes_per_gib_${state}`, sandboxesPerGib(pss.slope), "count", true);
      for (const gib of FIT_GIB) {
        const fit: Fit = fitInGib(gib, pss, { taps, addresses, diskFreeMiB: null, diskMiBPerSandbox: 0 });
        ctx.record(`fit_in_gib_g${gib}_${state}`, fit.count, "count", true);
        const key = `${state}_g${gib}`;
        fits[key] = [...((fits[key] as unknown[] | undefined) ?? []), { round, ...fit }];
      }
      // Shared file-backed memory per clone, at the largest count of the round.
      const top = points.at(-1);
      if (top) ctx.record(`pss_file_mib_per_sandbox_${state}`, top.fileMiB / top.count, "MiB");
    }
  }
  // What the churn left resident: the churned state's cost over the cold one, at counts both measured.
  const cold = new Map(byState("cold").rows.filter((r) => r.round === 0).map((r) => [r.count, r]));
  for (const r of byState("churned").rows) {
    const base = cold.get(r.count);
    if (base && r.processes === r.count) ctx.record("retained_after_churn_mib", (r.pssMiB - base.pssMiB) / r.count, "MiB");
  }
  ctx.details.fits = fits;
}
