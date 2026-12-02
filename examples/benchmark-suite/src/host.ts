/** Host-side readings for the density scenario: what the Firecracker
 * processes cost in memory, what a directory costs on disk, how much CPU the
 * daemon's process tree has used. Linux `/proc` only, and only meaningful when
 * the daemon runs on this machine. The parsers are pure and unit-tested; the
 * readers around them are thin. */

import { readdirSync, readFileSync, lstatSync } from "node:fs";
import { join } from "node:path";

const KIB_PER_MIB = 1024;

/** `/proc/<pid>/smaps_rollup` as kiB per field (`Pss_Anon`, `Pss_File`, `Rss`, ...). */
export function parseKbFields(text: string): Record<string, number> {
  const fields: Record<string, number> = {};
  for (const line of text.split("\n")) {
    const match = /^([A-Za-z_]+):\s+(\d+)\s+kB\s*$/.exec(line);
    if (match) fields[match[1] as string] = Number(match[2]);
  }
  return fields;
}

/** Memory of a set of processes, summed, in MiB. `pss` is what the processes
 * cost the host once shared pages are divided among their sharers; `anon` is
 * the part nobody shares (a booted guest's RAM, and every page a resumed guest
 * has written); `file` is the shared, page-cache-backed part (the memory file
 * a resumed clone maps). */
export interface ProcessMemory {
  processes: number;
  pssMiB: number;
  anonMiB: number;
  fileMiB: number;
  rssMiB: number;
}

export function sumMemory(rollups: readonly Record<string, number>[]): ProcessMemory {
  const total = (field: string) => rollups.reduce((acc, r) => acc + (r[field] ?? 0), 0) / KIB_PER_MIB;
  return { processes: rollups.length, pssMiB: total("Pss"), anonMiB: total("Pss_Anon"), fileMiB: total("Pss_File"), rssMiB: total("Rss") };
}

/** `MemAvailable` and `Cached` from `/proc/meminfo`, in MiB. */
export function parseMeminfo(text: string): { availableMiB: number; cachedMiB: number } {
  const fields = parseKbFields(text);
  const available = fields.MemAvailable;
  const cached = fields.Cached;
  if (available === undefined || cached === undefined) throw new Error("/proc/meminfo has no MemAvailable or Cached");
  return { availableMiB: available / KIB_PER_MIB, cachedMiB: cached / KIB_PER_MIB };
}

/** Processor time from `/proc/<pid>/stat`: user and system time of the process
 * and of the children it has waited for, in clock ticks. The command name may
 * contain spaces and parentheses, so fields are counted from the last `)`. */
export function parseCpuTicks(stat: string): { self: number; children: number } {
  const rest = stat.slice(stat.lastIndexOf(")") + 2).split(" ");
  // `rest` starts at field 3 (state); utime and stime are fields 14 and 15, cutime and cstime 16 and 17.
  const [utime, stime, cutime, cstime] = [11, 12, 13, 14].map((i) => Number(rest[i]));
  if ([utime, stime, cutime, cstime].some((v) => !Number.isFinite(v))) throw new Error("unparseable /proc stat line");
  return { self: (utime as number) + (stime as number), children: (cutime as number) + (cstime as number) };
}

/** Clock ticks per second; 100 on every Linux the daemon supports (`getconf CLK_TCK`). */
export const CLOCK_TICKS_PER_SECOND = 100;

export function readText(path: string): string {
  return readFileSync(path, "utf8");
}

/** The pid of the one running `sandkilnd`, or an error saying to pass `--daemon-pid`. */
export function findDaemonPid(): number {
  const pids: number[] = [];
  for (const entry of readdirSync("/proc")) {
    if (!/^\d+$/.test(entry)) continue;
    try {
      if (readText(`/proc/${entry}/comm`).trim() === "sandkilnd") pids.push(Number(entry));
    } catch {
      // The process exited while scanning.
    }
  }
  if (pids.length === 1) return pids[0] as number;
  throw new Error(
    pids.length === 0
      ? "no process named sandkilnd on this machine: the density scenario reads /proc, so run it on the daemon's host (or pass --daemon-pid)"
      : `${pids.length} processes named sandkilnd (${pids.join(", ")}): pass --daemon-pid`,
  );
}

/** Firecracker processes that are children of `daemonPid`: exactly the VMs it
 * owns, so another daemon's or a stray VM on the same box does not count. */
export function firecrackerChildren(daemonPid: number): number[] {
  const pids: number[] = [];
  for (const task of readdirSync(`/proc/${daemonPid}/task`)) {
    let children: string;
    try {
      children = readText(`/proc/${daemonPid}/task/${task}/children`);
    } catch {
      continue;
    }
    for (const word of children.split(/\s+/).filter(Boolean)) {
      try {
        if (readText(`/proc/${word}/comm`).trim() === "firecracker") pids.push(Number(word));
      } catch {
        // Exited between listing and reading.
      }
    }
  }
  return pids;
}

export function measureProcesses(pids: readonly number[]): ProcessMemory {
  const rollups: Record<string, number>[] = [];
  for (const pid of pids) {
    try {
      rollups.push(parseKbFields(readText(`/proc/${pid}/smaps_rollup`)));
    } catch (error) {
      // A VM that went away no longer costs anything. Anything else is a refusal to answer, and a
      // measurement of zero would pass for a result.
      if ((error as NodeJS.ErrnoException).code === "ENOENT" || (error as NodeJS.ErrnoException).code === "ESRCH") continue;
      throw new Error(
        `cannot read /proc/${pid}/smaps_rollup (${(error as NodeJS.ErrnoException).code}): Firecracker is not dumpable, so reading its memory accounting needs root or CAP_SYS_PTRACE. Run the density scenario as root.`,
      );
    }
  }
  return sumMemory(rollups);
}

export function readMeminfo(): { availableMiB: number; cachedMiB: number } {
  return parseMeminfo(readText("/proc/meminfo"));
}

/** CPU time, in seconds, used so far by the daemon and every child it has waited for. */
export function daemonCpuSeconds(daemonPid: number): number {
  const ticks = parseCpuTicks(readText(`/proc/${daemonPid}/stat`));
  return (ticks.self + ticks.children) / CLOCK_TICKS_PER_SECOND;
}

export interface DiskUsage {
  /** What the files occupy on disk: sparse holes cost nothing. */
  allocatedMiB: number;
  /** What the files claim to be. */
  apparentMiB: number;
}

/** Disk use of a file or directory tree. */
export function diskUsage(path: string): DiskUsage {
  const stat = lstatSync(path);
  if (!stat.isDirectory()) return { allocatedMiB: (stat.blocks * 512) / 1048576, apparentMiB: stat.size / 1048576 };
  const total: DiskUsage = { allocatedMiB: 0, apparentMiB: 0 };
  for (const entry of readdirSync(path)) {
    const sub = diskUsage(join(path, entry));
    total.allocatedMiB += sub.allocatedMiB;
    total.apparentMiB += sub.apparentMiB;
  }
  return total;
}
