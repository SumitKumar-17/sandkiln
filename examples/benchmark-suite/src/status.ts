/** `GET /status` called directly: only a few fields are needed, and it keeps
 * this module independent of the SDK's status types. */

import type { Connection } from "./context.ts";

export interface DaemonStatus {
  version: string;
  uptime_secs: number;
  counts: { sandboxes: number; held_snapshots: number; pools?: number };
  rootfs_clones: Record<string, number>;
  /** Absent on a daemon that predates the tap and address split. */
  tap_pool?: { size: number; free: number };
  ip_pool?: { size: number; free: number };
  /** State directory first, then the rootfs directory (omitted when it is the same volume). */
  disk?: { path: string; total_bytes: number; free_bytes: number }[];
}

export async function getStatus(connection: Connection): Promise<DaemonStatus> {
  const headers: Record<string, string> = {};
  if (connection.authToken !== undefined) headers.authorization = `Bearer ${connection.authToken}`;
  const res = await fetch(`${connection.baseUrl}/status`, { headers });
  if (!res.ok) throw new Error(`GET ${connection.baseUrl}/status failed: ${res.status} ${res.statusText}`);
  return (await res.json()) as DaemonStatus;
}
