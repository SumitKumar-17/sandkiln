/** Shapes shared by the runner, the formatters and `compare`. The JSON
 * result file is exactly `BenchmarkResult`, so it is the diffable contract. */

/** `MiB` and `count` are for the density scenario: memory and disk sizes, and how many sandboxes fit. */
export type Unit = "ms" | "ops/s" | "MiB" | "count";

/** Raw measurements for one named metric, in the order they were taken. */
export interface Metric {
  unit: Unit;
  /** Throughput metrics improve upward; latencies improve downward. */
  higherIsBetter: boolean;
  samples: number[];
}

export interface Summary {
  n: number;
  min: number;
  max: number;
  mean: number;
  median: number;
  p95: number;
  p99: number;
}

export interface Environment {
  date: string;
  daemonUrl: string;
  daemonVersion: string;
  daemonUptimeSecs: number;
  /** Free-form label from `--hardware`, e.g. "i9-13900K, 32 threads". */
  hardwareLabel: string | null;
  /** Only filled when the daemon is on this machine (loopback URL). */
  hostKernel: string | null;
  hostCpu: string | null;
  /** Read from inside a sandbox, so it is always available. */
  guestKernel: string | null;
  rootfsClones: Record<string, number>;
  liveSandboxesAtStart: number;
  node: string;
}

export interface RunOptions {
  iterations: number;
  /** Wait between iterations of the sequential benchmarks; 0 is back to back. */
  pauseMs: number;
  concurrency: number;
  execSamples: number;
  /** Registered image every sandbox booted from; null is the daemon default. */
  imageId: string | null;
  /** Sandbox counts the density scenario measures at, ascending. Absent in results from before it existed. */
  densityCounts?: number[];
  /** Seconds the density scenario waits after reaching a state before sampling. */
  settleSecs?: number;
  /** How many times the density scenario repeats the cold and resumed states. */
  densityRounds?: number;
  /** CIDR every sandbox's egress policy denies, or null for no policy. Absent in results from before this option. */
  egressDenyCidr?: string | null;
}

export interface BenchmarkResult {
  schema: 1;
  options: RunOptions;
  environment: Environment;
  metrics: Record<string, Metric & { summary: Summary }>;
  /** Structured detail a benchmark wants kept next to its metrics (density: every measured point, the limits and notes). */
  details?: Record<string, unknown>;
}
