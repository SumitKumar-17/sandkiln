from __future__ import annotations

from dataclasses import dataclass

from ._config import resolve_auth_token, resolve_base_url
from ._http import request


@dataclass(frozen=True)
class DaemonStatus:
    """Host health and capacity, from `GET /status`. `warnings` holds
    plain-language conditions to act on and is empty when healthy."""

    version: str
    uptime_secs: int
    auth_enabled: bool
    jailer_enabled: bool
    sandboxes: int
    held_snapshots: int
    retired_checkpoints: int
    pools: int
    pool_warm_ready: int
    tap_devices_free: int
    tap_devices_total: int
    tap_devices_in_use: int | None
    ip_free: int | None
    ip_total: int | None
    ips_held_by_snapshots: int | None
    sandboxes_created_total: int
    rootfs_clones_reflink: int
    rootfs_clones_copy: int
    disk: list[dict]
    warnings: list[str]
    # Operator limits; `None` = unlimited (or an older daemon that does not report them).
    max_sandboxes: int | None = None
    max_sandbox_lifetime_secs: int | None = None
    # Firecracker release the daemon drives (`v1.18.0`); `None` when unknown or on an older daemon.
    firecracker_version: str | None = None


def get_status(base_url: str | None = None, auth_token: str | None = None) -> DaemonStatus:
    """Fetch the daemon's `/status` document."""
    body = request(resolve_base_url(base_url), "GET", "/status", resolve_auth_token(auth_token))
    return to_daemon_status(body)


def to_daemon_status(body: dict) -> DaemonStatus:
    counts = body["counts"]
    return DaemonStatus(
        version=body["version"],
        uptime_secs=body["uptime_secs"],
        auth_enabled=body["auth_enabled"],
        jailer_enabled=body["jailer_enabled"],
        sandboxes=counts["sandboxes"],
        held_snapshots=counts["held_snapshots"],
        retired_checkpoints=counts["retired_checkpoints"],
        pools=counts["pools"],
        pool_warm_ready=counts["pool_warm_ready"],
        tap_devices_free=body["tap_pool"]["free"],
        tap_devices_total=body["tap_pool"]["size"],
        tap_devices_in_use=body["tap_pool"].get("in_use"),
        ip_free=(body.get("ip_pool") or {}).get("free"),
        ip_total=(body.get("ip_pool") or {}).get("size"),
        ips_held_by_snapshots=(body.get("ip_pool") or {}).get("held_by_snapshots"),
        sandboxes_created_total=body["sandboxes_created_total"],
        rootfs_clones_reflink=body["rootfs_clones"]["reflink"],
        rootfs_clones_copy=body["rootfs_clones"]["copy"],
        disk=body["disk"],
        warnings=body["warnings"],
        max_sandboxes=(body.get("limits") or {}).get("max_sandboxes"),
        max_sandbox_lifetime_secs=(body.get("limits") or {}).get("max_sandbox_lifetime_secs"),
        firecracker_version=body.get("firecracker_version"),
    )
