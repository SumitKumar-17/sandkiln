import { InvalidArgumentError } from "commander";
import type { DaemonStatus, DirEntry, DriveInfo, ExecStreamSession, ImageInfo, KillExecStreamResult, MountInfo, PoolInfo, SandboxInfo, SnapshotInfo } from "sandkiln";

/**
 * A plain `Error` here crashes with a raw stack trace instead of the
 * clean `error: ...` message every other failure in this CLI produces —
 * commander only turns a thrown error into that clean message when it's
 * tagged `commander.invalidArgument`, which is what this class does.
 */
export function parseTag(value: string, previous: Record<string, string>): Record<string, string> {
  const separatorIndex = value.indexOf("=");
  if (separatorIndex === -1) {
    throw new InvalidArgumentError(`--tag expects key=value, got: ${value}`);
  }
  previous[value.slice(0, separatorIndex)] = value.slice(separatorIndex + 1);
  return previous;
}

/** Same `key=value` shape as `parseTag`, a separate function (not a
 * shared factory) purely so the error message names the right flag. */
export function parseEnvVar(value: string, previous: Record<string, string>): Record<string, string> {
  const separatorIndex = value.indexOf("=");
  if (separatorIndex === -1) {
    throw new InvalidArgumentError(`--env expects key=value, got: ${value}`);
  }
  previous[value.slice(0, separatorIndex)] = value.slice(separatorIndex + 1);
  return previous;
}

/** Accumulates a repeatable flag's raw values into an array, in order —
 * used for `--allow-cidr`/`--deny-cidr`. No CIDR-shape validation here:
 * the daemon already rejects a malformed one with a clean `400` (see
 * `validate_cidr` in `sandkiln_vmm::egress`), so duplicating that check
 * client-side would just be two places that can disagree about what a
 * valid CIDR looks like. */
export function accumulate(value: string, previous: string[]): string[] {
  previous.push(value);
  return previous;
}

/**
 * Parses a repeatable `--drive <id>` / `--drive <id>:ro` flag into the
 * `{ id, readOnly }` shape `Sandbox.create`'s `drives` option expects —
 * `:ro` is the only recognized suffix (read-only); anything else after
 * the id is rejected rather than silently ignored.
 */
export function parseDriveAttachment(
  value: string,
  previous: { id: string; readOnly?: boolean }[],
): { id: string; readOnly?: boolean }[] {
  const separatorIndex = value.indexOf(":");
  if (separatorIndex === -1) {
    previous.push({ id: value });
    return previous;
  }
  const id = value.slice(0, separatorIndex);
  const suffix = value.slice(separatorIndex + 1);
  if (suffix !== "ro") {
    throw new InvalidArgumentError(`--drive expects <id> or <id>:ro, got: ${value}`);
  }
  previous.push({ id, readOnly: true });
  return previous;
}

/**
 * Returns a commander argument parser for a flag that must be a positive
 * whole number (`--vcpu`, `--mem`) — `flag` is only used to name the
 * flag in the error message on invalid input, so one bad `Number(...)`
 * (`NaN`, `0`, a fraction) fails the command loudly instead of silently
 * turning into "no override" once it reaches the daemon.
 */
export function parsePositiveInt(flag: string): (value: string) => number {
  return (value: string): number => {
    const parsed = Number(value);
    if (!Number.isInteger(parsed) || parsed <= 0) {
      throw new InvalidArgumentError(`${flag} expects a positive whole number, got: ${value}`);
    }
    return parsed;
  };
}

/**
 * Returns a commander argument parser for `chmod`'s `<mode>` — always
 * parsed as octal digits with no `0o`/`0` prefix required, matching the
 * `chmod` shell command's own convention (`chmod 644 file`, not
 * `chmod 0o644 file`).
 */
export function parseOctalMode(value: string): number {
  if (!/^[0-7]{1,4}$/.test(value)) {
    throw new InvalidArgumentError(`<mode> expects 1-4 octal digits (e.g. 644), got: ${value}`);
  }
  return parseInt(value, 8);
}

/**
 * Like `parsePositiveInt`, but allows `0` — for flags where zero is a
 * meaningful value (e.g. `truncate`'s `<size>`, unlike `--vcpu`/`--mem`
 * where `0` is always meaningless).
 */
export function parseNonNegativeInt(flag: string): (value: string) => number {
  return (value: string): number => {
    const parsed = Number(value);
    if (!Number.isInteger(parsed) || parsed < 0) {
      throw new InvalidArgumentError(`${flag} expects a non-negative whole number, got: ${value}`);
    }
    return parsed;
  };
}

/** What `kiln sandbox exec` exits with when `--timeout` killed the command,
 * the same code coreutils `timeout` uses. */
export const EXEC_TIMEOUT_EXIT_CODE = 124;

/** What the CLI prints and exits with for a command the sandbox killed at its
 * `--timeout`: the partial output as the command produced it, then a note. */
export function execTimeoutReport(error: { stdout: string; stderr: string; timeoutSeconds: number }): {
  stdout: string;
  stderr: string;
  exitCode: number;
} {
  return {
    stdout: error.stdout,
    stderr: `${error.stderr}kiln: command timed out after ${error.timeoutSeconds}s and was killed\n`,
    exitCode: EXEC_TIMEOUT_EXIT_CODE,
  };
}

function formatSandboxLine(info: SandboxInfo): string {
  const tags = Object.entries(info.tags)
    .map(([k, v]) => `${k}=${v}`)
    .join(",");
  return `${info.id}  ${info.createdAt.toISOString()}  ${info.name ?? "-"}  ${tags}`;
}

export function formatSandboxList(sandboxes: SandboxInfo[]): string {
  if (sandboxes.length === 0) {
    return "no sandboxes\n";
  }
  return sandboxes.map(formatSandboxLine).join("\n") + "\n";
}

function formatSnapshotLine(info: SnapshotInfo): string {
  const tags = Object.entries(info.tags)
    .map(([k, v]) => `${k}=${v}`)
    .join(",");
  const forked = info.forkedInto !== null ? `  forked_into=${info.forkedInto}` : "";
  return `${info.id}  source=${info.sourceSandboxId}  ${info.createdAt.toISOString()}  ${tags}${forked}`;
}

export function formatSnapshotList(snapshots: SnapshotInfo[]): string {
  if (snapshots.length === 0) {
    return "no snapshots\n";
  }
  return snapshots.map(formatSnapshotLine).join("\n") + "\n";
}

function formatImageLine(info: ImageInfo): string {
  const inUseBy = info.inUseBy ?? "not in use";
  return `${info.id}  ${info.sizeMib}MiB  ${info.createdAt.toISOString()}  ${inUseBy}`;
}

export function formatImageList(images: ImageInfo[]): string {
  if (images.length === 0) {
    return "no images\n";
  }
  return images.map(formatImageLine).join("\n") + "\n";
}

function formatDriveLine(info: DriveInfo): string {
  const holders =
    info.attachedTo.length === 0
      ? "not attached"
      : info.attachedTo.map((h) => `${h.holder}${h.readOnly ? ":ro" : ""}`).join(",");
  return `${info.id}  ${info.sizeMib}MiB  ${info.createdAt.toISOString()}  ${holders}`;
}

export function formatDriveList(drives: DriveInfo[]): string {
  if (drives.length === 0) {
    return "no drives\n";
  }
  return drives.map(formatDriveLine).join("\n") + "\n";
}

function formatMountLine(info: MountInfo): string {
  return `${info.id}  ${info.bucket}@${info.endpoint} -> ${info.mountPath}${info.readOnly ? " (ro)" : ""}`;
}

export function formatMountList(mounts: MountInfo[]): string {
  if (mounts.length === 0) {
    return "no mounts\n";
  }
  return mounts.map(formatMountLine).join("\n") + "\n";
}

function formatPoolLine(info: PoolInfo): string {
  const claimedPart = info.maxCount === null ? `claimed ${info.claimed}` : `claimed ${info.claimed}/${info.maxCount}`;
  return `${info.id}  ${info.imageId ?? "-"}  ${info.vcpuCount}vcpu/${info.memSizeMib}MiB  warm ${info.warmReady}/${info.warmCount}  ${claimedPart}`;
}

export function formatPoolList(pools: PoolInfo[]): string {
  if (pools.length === 0) {
    return "no pools\n";
  }
  return pools.map(formatPoolLine).join("\n") + "\n";
}

function formatDirEntryLine(entry: DirEntry): string {
  const kind = entry.isDir ? "d" : entry.isSymlink ? "l" : "-";
  const mode = entry.mode.toString(8).padStart(3, "0");
  return `${kind}${mode}  ${entry.size}  ${entry.mtime.toISOString()}  ${entry.name}`;
}

export function formatDirEntryList(entries: DirEntry[]): string {
  if (entries.length === 0) {
    return "empty directory\n";
  }
  return entries.map(formatDirEntryLine).join("\n") + "\n";
}

function formatExecStreamLine(session: ExecStreamSession): string {
  const command = [session.command, ...session.args].join(" ");
  const status = session.exitCode === null ? "running" : `exited ${session.exitCode}${session.timedOut ? " (timed out)" : ""}`;
  return `${session.id}  ${session.startedAt.toISOString()}  ${status}  ${command}`;
}

const SIGNAL_NAMES: Record<string, string> = { term: "SIGTERM", kill: "SIGKILL", int: "SIGINT", hup: "SIGHUP" };

/** One line saying what `kiln sandbox kill` did. */
export function formatKillResult(sessionId: string, result: KillExecStreamResult): string {
  const name = SIGNAL_NAMES[result.signal] ?? result.signal;
  if (!result.signaled) {
    return `session ${sessionId} had already exited with code ${result.exitCode ?? "unknown"}\n`;
  }
  const sent = result.escalated ? `${name} ignored, escalated to SIGKILL` : `sent ${name}`;
  const outcome = result.exited ? `exited with code ${result.exitCode ?? "unknown"}` : "still running (not seen to exit)";
  return `session ${sessionId}: ${sent}, ${outcome}\n`;
}

export function formatExecStreamList(sessions: ExecStreamSession[]): string {
  if (sessions.length === 0) {
    return "no exec-stream sessions\n";
  }
  return sessions.map(formatExecStreamLine).join("\n") + "\n";
}

function humanBytes(bytes: number): string {
  const gib = bytes / 1024 ** 3;
  return gib >= 1 ? `${gib.toFixed(1)} GiB` : `${Math.round(bytes / 1024 ** 2)} MiB`;
}

function humanDuration(secs: number): string {
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  return d > 0 ? `${d}d ${h}h` : h > 0 ? `${h}h ${m}m` : `${m}m ${secs % 60}s`;
}

export function formatStatus(s: DaemonStatus): string {
  const lines = [
    `sandkilnd ${s.version}${s.firecrackerVersion ? `  firecracker ${s.firecrackerVersion}` : ""}  up ${humanDuration(s.uptimeSecs)}  auth ${s.authEnabled ? "on" : "OFF"}  jailer ${s.jailerEnabled ? "on" : "off"}`,
    `sandboxes   ${s.counts.sandboxes} live, ${s.sandboxesCreatedTotal} created since start`,
    `snapshots   ${s.counts.heldSnapshots} held, ${s.counts.retiredCheckpoints} retired`,
    `pools       ${s.counts.pools} configured, ${s.counts.poolWarmReady} warm ready`,
    ...(s.limits && (s.limits.maxSandboxes !== undefined || s.limits.maxSandboxLifetimeSecs !== undefined)
      ? [
          `limits      ${s.limits.maxSandboxes !== undefined ? `${s.counts.sandboxes}/${s.limits.maxSandboxes} sandboxes` : "sandboxes unlimited"}, ${
            s.limits.maxSandboxLifetimeSecs !== undefined ? `lifetime ${humanDuration(s.limits.maxSandboxLifetimeSecs)}` : "lifetime unlimited"
          }`,
        ]
      : []),
    `tap devices ${s.tapPool.free}/${s.tapPool.size} free`,
    ...(s.ipPool ? [`guest IPs    ${s.ipPool.free}/${s.ipPool.size} free, ${s.ipPool.heldBySnapshots} held by snapshots`] : []),
    `rootfs      ${s.rootfsClones.reflink} reflink, ${s.rootfsClones.copy} copy clones`,
    ...s.disk.map((d) => `disk        ${humanBytes(d.freeBytes)} free of ${humanBytes(d.totalBytes)}  ${d.path}`),
  ];
  if (s.warnings.length > 0) {
    lines.push("", ...s.warnings.map((w) => `warning: ${w}`));
  }
  return lines.join("\n") + "\n";
}
