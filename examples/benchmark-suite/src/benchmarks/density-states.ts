/** How the density scenario reaches each state it measures. Every function
 * leaves exactly the sandboxes (or snapshots) it returns, and the caller
 * measures them and then calls `ctx.cleanup()`. */

import { Sandbox } from "sandkiln";
import type { BenchContext } from "../context.ts";

/** Creates in small batches: enough parallelism to keep a 64-sandbox state
 * quick, not so much that the daemon's own work distorts the idle reading. */
const BATCH = 8;

async function inBatches<T>(count: number, work: (index: number) => Promise<T>): Promise<T[]> {
  const out: T[] = [];
  for (let start = 0; start < count; start += BATCH) {
    out.push(...(await Promise.all(Array.from({ length: Math.min(BATCH, count - start) }, (_, i) => work(start + i)))));
  }
  return out;
}

/** Booted, and each has answered one command, so the guest agent is up. */
export async function coldSandboxes(ctx: BenchContext, count: number): Promise<Sandbox[]> {
  return inBatches(count, async () => {
    const sandbox = await ctx.create();
    await sandbox.runCommand("true");
    return sandbox;
  });
}

/** Cold, then 200 MiB written into guest memory and freed again (the default guest's tmpfs holds about 243 MiB). The guest
 * returns the pages to its own free list; whether the host gets them back is
 * what the scenario measures. */
export async function churnedSandboxes(ctx: BenchContext, count: number): Promise<Sandbox[]> {
  const sandboxes = await coldSandboxes(ctx, count);
  await inBatches(count, async (i) => {
    const result = await (sandboxes[i] as Sandbox).runCommand("sh", ["-c", "dd if=/dev/zero of=/dev/shm/churn bs=1M count=200 && rm /dev/shm/churn && sync"]);
    if (result.exitCode !== 0) throw new Error(`the churn command failed in a guest: exit ${result.exitCode}: ${result.stderr.trim()}`);
  });
  return sandboxes;
}

/** Cold sandboxes frozen into snapshots; the sandboxes themselves are gone. A batch is frozen
 * before the next is created, and a snapshot gives its tap back, so the count is bounded by
 * addresses and disk, not by the tap pool. */
export async function suspendedSandboxes(ctx: BenchContext, count: number): Promise<string[]> {
  const ids: string[] = [];
  for (let start = 0; start < count; start += BATCH) {
    const sandboxes = await coldSandboxes(ctx, Math.min(BATCH, count - start));
    ids.push(...(await Promise.all(sandboxes.map((s) => s.snapshot()))));
  }
  return ids;
}

/** Frozen, then resumed from the snapshot, which is what a warm pool claim does. */
export async function resumedSandboxes(ctx: BenchContext, count: number): Promise<Sandbox[]> {
  const snapshots = await suspendedSandboxes(ctx, count);
  return inBatches(count, async (i) => {
    const sandbox = await Sandbox.resume(snapshots[i] as string, ctx.connection);
    await sandbox.runCommand("true");
    return sandbox;
  });
}
