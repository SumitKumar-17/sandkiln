/** The arithmetic of the density scenario: a line through (count, host
 * memory), how many sandboxes that line says fit, and which counts are worth
 * measuring on this host. Pure, so it is unit-tested without a daemon. */

export interface Point {
  x: number;
  y: number;
}

export interface Line {
  /** MiB per sandbox. */
  slope: number;
  /** MiB that do not scale with the count: the part of the cost shared by every sandbox. */
  intercept: number;
}

/** Least-squares line through the points. One point gives a line through the
 * origin; a single distinct x cannot give a slope, so that is an error. */
export function fitLine(points: readonly Point[]): Line {
  if (points.length === 0) throw new RangeError("cannot fit a line to zero points");
  if (points.length === 1) {
    const p = points[0] as Point;
    if (p.x === 0) throw new RangeError("cannot fit a line to a single point at x = 0");
    return { slope: p.y / p.x, intercept: 0 };
  }
  const n = points.length;
  const meanX = points.reduce((a, p) => a + p.x, 0) / n;
  const meanY = points.reduce((a, p) => a + p.y, 0) / n;
  const sxx = points.reduce((a, p) => a + (p.x - meanX) ** 2, 0);
  if (sxx === 0) throw new RangeError("cannot fit a line when every count is the same");
  const sxy = points.reduce((a, p) => a + (p.x - meanX) * (p.y - meanY), 0);
  const slope = sxy / sxx;
  return { slope, intercept: meanY - slope * meanX };
}

/** Sandboxes per GiB at `mibPerSandbox`, or `Infinity` when a sandbox costs nothing. */
export function sandboxesPerGib(mibPerSandbox: number): number {
  return mibPerSandbox <= 0 ? Infinity : 1024 / mibPerSandbox;
}

export type Limit = "memory" | "tap pool" | "addresses" | "disk";

export interface Fit {
  count: number;
  /** What stops it at `count`. */
  bindingLimit: Limit;
}

/** How many sandboxes fit in `gib` of RAM with this line, and which limit
 * binds first once the tap pool, the address space and free disk are
 * included. `diskMiBPerSandbox` is what one sandbox of this state occupies on
 * disk (a suspended one has no RAM cost but still takes disk). */
export function fitInGib(
  gib: number,
  line: Line,
  limits: { taps: number | null; addresses: number; diskFreeMiB: number | null; diskMiBPerSandbox: number },
): Fit {
  const byMemory = line.slope <= 0 ? Infinity : Math.floor((gib * 1024 - line.intercept) / line.slope);
  const candidates: [Limit, number][] = [["memory", Math.max(0, byMemory)], ["addresses", limits.addresses]];
  if (limits.taps !== null) candidates.push(["tap pool", limits.taps]);
  if (limits.diskFreeMiB !== null && limits.diskMiBPerSandbox > 0) {
    candidates.push(["disk", Math.floor(limits.diskFreeMiB / limits.diskMiBPerSandbox)]);
  }
  const [bindingLimit, count] = candidates.reduce((best, c) => (c[1] < best[1] ? c : best));
  return { count, bindingLimit };
}

export interface Plan {
  counts: number[];
  /** Counts that were asked for and skipped, each with the reason. */
  skipped: { count: number; reason: string }[];
}

/** Keeps the requested counts this host can take: not more than the free taps
 * or addresses, and not so many that the predicted memory use passes
 * `maxMemoryFraction` of what is available. `estimateMiBPerSandbox` is the
 * cost expected per sandbox (a measurement from a smaller count, or a
 * conservative guess before there is one). */
export function planCounts(
  requested: readonly number[],
  limits: { freeTaps: number; freeAddresses: number; availableMiB: number; estimateMiBPerSandbox: number },
  maxMemoryFraction = 0.5,
): Plan {
  const counts: number[] = [];
  const skipped: Plan["skipped"] = [];
  for (const count of requested) {
    if (count > limits.freeTaps) skipped.push({ count, reason: `tap pool: only ${limits.freeTaps} free` });
    else if (count > limits.freeAddresses) skipped.push({ count, reason: `addresses: only ${limits.freeAddresses} free` });
    else if (count * limits.estimateMiBPerSandbox > limits.availableMiB * maxMemoryFraction) {
      skipped.push({
        count,
        reason: `memory: ${count} x ${limits.estimateMiBPerSandbox.toFixed(0)} MiB is over ${Math.round(maxMemoryFraction * 100)}% of the ${limits.availableMiB.toFixed(0)} MiB available`,
      });
    } else counts.push(count);
  }
  return { counts, skipped };
}
