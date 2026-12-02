from __future__ import annotations

import base64
from dataclasses import dataclass, field
from datetime import datetime, timezone
from urllib.parse import urlencode

from ._config import resolve_auth_token, resolve_base_url
from ._http import request
from .errors import SandkilnApiError, as_exec_timeout
from .streams import (
    DEFAULT_COLS,
    DEFAULT_ROWS,
    ExecStreamSession,
    KillResult,
    LogStream,
    PtySession,
    exec_stream_session_from_body,
    kill_path,
    kill_result_from_body,
    logs_path,
    pty_path,
    stdin_body,
    stdin_path,
)
from .transfer import DEFAULT_CONCURRENCY, Exclude, TransferResult, download_dir, upload_dir
from .tunnel import TunnelHandle, open_tunnel
from ._ws import WebSocketConnection


@dataclass(frozen=True)
class DriveAttachment:
    """A persistent drive (see `Drive.create`) to attach at boot, each
    becoming its own block device inside the guest. A read-write
    attachment (the default, `read_only=False`) needs exclusive access -
    the daemon rejects it with a 409 if the drive is already attached
    anywhere; `read_only=True` may coexist with any number of other
    read-only attachments of the same drive, but still conflicts with an
    existing read-write one."""

    id: str
    read_only: bool = False


@dataclass(frozen=True)
class ExecResult:
    stdout: str
    stderr: str
    exit_code: int


@dataclass(frozen=True)
class DirEntry:
    """One entry from `Sandbox.list_dir()` - `mode` is permission bits
    only (e.g. `0o644`), the same shape `Sandbox.chmod()` takes, so an
    entry's `mode` can be handed straight back to `chmod()`."""

    name: str
    is_dir: bool
    is_symlink: bool
    size: int
    mode: int
    mtime: datetime


@dataclass(frozen=True)
class SandboxInfo:
    id: str
    created_at: datetime
    tags: dict[str, str] = field(default_factory=dict)
    name: str | None = None


@dataclass(frozen=True)
class StopResult:
    """Result of `Sandbox.stop()`. `kept` is `False` either because the
    caller explicitly asked for full destruction (`keep=False`) or because
    this particular sandbox had nothing new to preserve (a fork of a
    snapshot — its state already lives in the snapshot it came from)."""

    kept: bool
    snapshot_id: str | None = None


@dataclass(frozen=True)
class MountInfo:
    """One active remote-storage mount, as returned by `Sandbox.mount()`/
    `Sandbox.list_mounts()`. Never carries credentials — those exist only
    as a `0600` file inside the guest, not in any daemon-side record."""

    id: str
    bucket: str
    endpoint: str
    mount_path: str
    read_only: bool


@dataclass(frozen=True)
class SnapshotInfo:
    id: str
    source_sandbox_id: str
    created_at: datetime
    tags: dict[str, str] = field(default_factory=dict)
    # Id of the live sandbox currently forked from this snapshot, if any —
    # see `Sandbox.fork`. While set, `Sandbox.fork`/`Sandbox.resume` on
    # this snapshot id both raise `SandkilnApiError` with status 409.
    forked_into: str | None = None
    # Carried over from the sandbox this was taken from, if any — see
    # `CreateSandboxOptions`'s `name`.
    name: str | None = None


def _drive_attachment_to_dict(attachment: DriveAttachment) -> dict[str, object]:
    return {"id": attachment.id, "read_only": attachment.read_only}


def _mount_info_from_response(response: dict[str, object]) -> MountInfo:
    return MountInfo(
        id=response["id"],
        bucket=response["bucket"],
        endpoint=response["endpoint"],
        mount_path=response["mount_path"],
        read_only=response["read_only"],
    )


def _preview_url(base_url: str, sandbox_id: str, port: int, path: str, response: dict) -> str:
    normalized_path = path if path.startswith("/") else f"/{path}"
    signature = response.get("signature")
    suffix = f"?{urlencode({'sk_sig': signature})}" if signature else ""
    return f"{base_url}/sandboxes/{sandbox_id}/preview/{port}{normalized_path}{suffix}"


def _build_rate_limit(bandwidth_bytes_per_sec: int | None, ops_per_sec: int | None) -> dict[str, int] | None:
    """`None` when the caller didn't set either sub-field — only includes
    the ones actually set, mirroring the daemon's own per-field
    `#[serde(default)]` optionality rather than always sending both keys."""
    if bandwidth_bytes_per_sec is None and ops_per_sec is None:
        return None
    body: dict[str, int] = {}
    if bandwidth_bytes_per_sec is not None:
        body["bandwidth_bytes_per_sec"] = bandwidth_bytes_per_sec
    if ops_per_sec is not None:
        body["ops_per_sec"] = ops_per_sec
    return body


def _build_egress(mode: str | None, allow_cidrs: list[str] | None, deny_cidrs: list[str] | None) -> dict[str, object] | None:
    """`None` when `mode` wasn't set — `allow_cidrs`/`deny_cidrs` alone,
    without a `mode`, are meaningless and silently ignored, same as
    omitting an egress policy entirely."""
    if mode is None:
        return None
    body: dict[str, object] = {"mode": mode}
    if allow_cidrs is not None:
        body["allow_cidrs"] = allow_cidrs
    if deny_cidrs is not None:
        body["deny_cidrs"] = deny_cidrs
    return body


class Sandbox:
    """A handle to one sandkiln sandbox. Construct via `Sandbox.create()`
    or `Sandbox.attach()`, not directly."""

    def __init__(self, id: str, base_url: str, auth_token: str | None):
        self.id = id
        self._base_url = base_url
        self._auth_token = auth_token

    @classmethod
    def create(
        cls,
        name: str | None = None,
        tags: dict[str, str] | None = None,
        base_url: str | None = None,
        auth_token: str | None = None,
        vcpu_count: int | None = None,
        mem_size_mib: int | None = None,
        image_id: str | None = None,
        rate_limit_bandwidth_bytes_per_sec: int | None = None,
        rate_limit_ops_per_sec: int | None = None,
        drives: list[DriveAttachment] | None = None,
        env: dict[str, str] | None = None,
        egress_mode: str | None = None,
        egress_allow_cidrs: list[str] | None = None,
        egress_deny_cidrs: list[str] | None = None,
        max_lifetime_secs: int | None = None,
    ) -> "Sandbox":
        """`name` is a caller-given identity, unique among live sandboxes
        and held snapshots at the moment it's claimed — the daemon rejects
        a taken name with a 409. Optional; omit for an anonymous sandbox,
        same as before this existed. See `Sandbox.by_name`/
        `Sandbox.get_or_create` for finding a named sandbox again later.

        `vcpu_count`/`mem_size_mib` override the daemon's configured
        defaults for this one sandbox; omitted (the default) uses them
        unchanged. The daemon rejects a value of `0` or anything above its
        configured ceiling (`SANDKILN_MAX_VCPU_COUNT`/
        `SANDKILN_MAX_MEM_SIZE_MIB`) with a 400.

        `image_id` boots from a registered image (see `Image.register`)
        instead of the daemon's configured default rootfs; omitted keeps
        today's behavior unchanged. Raises `SandkilnApiError` with status
        404 if no image with this id is currently registered.

        `rate_limit_bandwidth_bytes_per_sec`/`rate_limit_ops_per_sec` cap
        host I/O via Firecracker's own token-bucket rate limiter, applied
        to the rootfs drive, every attached drive, and both directions of
        the network interface. Both omitted (the default) means unlimited
        host I/O, unchanged from before this existed. A `0` for either
        raises `SandkilnApiError` with status 400 — meaningless, rejected
        outright rather than silently treated as unlimited.

        `drives` attaches existing persistent drives (see `Drive.create`)
        at boot time. Omitted means no drives, unchanged from before this
        existed.

        `env` is baked in for this sandbox's whole lifetime: merged as the
        base layer under any `env` passed to `run_command()` (that wins on
        a key conflict), so a variable doesn't need repeating on every
        call. Persists through `snapshot()`/`resume()`/`fork()`, exactly
        like `tags`.

        `egress_mode` (`"allow_all"` or `"deny_all"`) sets the sandbox's
        outbound network policy — omitted means today's behavior,
        unchanged: unrestricted outbound through the shared bridge's
        existing catch-all rule. `egress_allow_cidrs`/`egress_deny_cidrs`
        are meaningless without `egress_mode` set. Enforced with one
        dedicated iptables chain per sandbox, deny always winning over
        allow on overlap. Gateway-bound traffic (DNS to the bridge's own
        IP) is structurally exempt from either mode. Persists through
        `snapshot()`/`resume()`/`fork()`.

        `max_lifetime_secs` is how long this sandbox may run before the
        daemon destroys it (nothing is snapshotted; its history ends as
        `lifetime_exceeded`). It defaults to the daemon's
        `SANDKILN_MAX_SANDBOX_LIFETIME_SECS`, which is also the ceiling: a
        larger value, or `0`, raises `SandkilnApiError` with status 400. The
        span starts when the VM starts running, so a resumed sandbox gets
        the daemon default again.

        Raises `SandkilnSandboxLimitError` (status 429) when the daemon is
        already running its `max_sandboxes`."""
        resolved_base_url = resolve_base_url(base_url)
        resolved_token = resolve_auth_token(auth_token)
        body: dict[str, object] = {}
        if name is not None:
            body["name"] = name
        if tags is not None:
            body["tags"] = tags
        if vcpu_count is not None:
            body["vcpu_count"] = vcpu_count
        if mem_size_mib is not None:
            body["mem_size_mib"] = mem_size_mib
        if image_id is not None:
            body["image_id"] = image_id
        rate_limit = _build_rate_limit(rate_limit_bandwidth_bytes_per_sec, rate_limit_ops_per_sec)
        if rate_limit is not None:
            body["rate_limit"] = rate_limit
        if drives is not None:
            body["drives"] = [_drive_attachment_to_dict(d) for d in drives]
        if env is not None:
            body["env"] = env
        egress = _build_egress(egress_mode, egress_allow_cidrs, egress_deny_cidrs)
        if egress is not None:
            body["egress"] = egress
        if max_lifetime_secs is not None:
            body["max_lifetime_secs"] = max_lifetime_secs
        response = request(resolved_base_url, "POST", "/sandboxes", resolved_token, body or None)
        return cls(response["id"], resolved_base_url, resolved_token)

    @classmethod
    def attach(cls, id: str, base_url: str | None = None, auth_token: str | None = None) -> "Sandbox":
        """Wraps an already-existing sandbox id without a network
        round-trip — for a process that only has an id from elsewhere and
        needs a handle to call instance methods on."""
        return cls(id, resolve_base_url(base_url), resolve_auth_token(auth_token))

    @classmethod
    def by_name(cls, name: str, base_url: str | None = None, auth_token: str | None = None) -> "Sandbox":
        """Resolves a name to a live sandbox and returns a handle to it —
        a network round-trip, unlike `attach`, since the id isn't known up
        front. Only resolves a *live* sandbox: if this name currently
        belongs to a stopped (snapshotted) sandbox instead, the daemon
        raises `SandkilnApiError` with status 409 rather than silently
        resuming it — use `Sandbox.get_or_create` if that's what you
        want."""
        resolved_base_url = resolve_base_url(base_url)
        resolved_token = resolve_auth_token(auth_token)
        response = request(resolved_base_url, "GET", f"/sandboxes/by-name/{name}", resolved_token)
        return cls(response["id"], resolved_base_url, resolved_token)

    @classmethod
    def get_or_create(
        cls,
        name: str,
        tags: dict[str, str] | None = None,
        base_url: str | None = None,
        auth_token: str | None = None,
        vcpu_count: int | None = None,
        mem_size_mib: int | None = None,
        rate_limit_bandwidth_bytes_per_sec: int | None = None,
        rate_limit_ops_per_sec: int | None = None,
        drives: list[DriveAttachment] | None = None,
        env: dict[str, str] | None = None,
        egress_mode: str | None = None,
        egress_allow_cidrs: list[str] | None = None,
        egress_deny_cidrs: list[str] | None = None,
        max_lifetime_secs: int | None = None,
    ) -> tuple["Sandbox", bool]:
        """Resolves `name` to a sandbox in one call, creating it if it
        doesn't exist yet: a live sandbox with this name is returned
        as-is, a stopped (snapshotted) one is resumed, and otherwise a
        fresh sandbox is created and given this name. `tags`/
        `vcpu_count`/`mem_size_mib`/rate limit/egress options only apply
        to the create-fresh case — resuming an existing snapshot uses
        what was recorded on it when it was taken, same as
        `Sandbox.resume`. See `Sandbox.create` for what the rate-limit
        and egress options mean.

        Returns `(sandbox, created)` — `created` is `True` only when this
        call actually booted a brand-new sandbox from the base rootfs.

        Race-safe on the daemon side: two concurrent calls for the same
        brand-new name can't both create a sandbox — the second sees the
        first's result instead."""
        resolved_base_url = resolve_base_url(base_url)
        resolved_token = resolve_auth_token(auth_token)
        body: dict[str, object] = {"name": name}
        if tags is not None:
            body["tags"] = tags
        if vcpu_count is not None:
            body["vcpu_count"] = vcpu_count
        if mem_size_mib is not None:
            body["mem_size_mib"] = mem_size_mib
        rate_limit = _build_rate_limit(rate_limit_bandwidth_bytes_per_sec, rate_limit_ops_per_sec)
        if rate_limit is not None:
            body["rate_limit"] = rate_limit
        if drives is not None:
            body["drives"] = [_drive_attachment_to_dict(d) for d in drives]
        if env is not None:
            body["env"] = env
        egress = _build_egress(egress_mode, egress_allow_cidrs, egress_deny_cidrs)
        if egress is not None:
            body["egress"] = egress
        if max_lifetime_secs is not None:
            body["max_lifetime_secs"] = max_lifetime_secs
        response = request(resolved_base_url, "POST", "/sandboxes/get-or-create", resolved_token, body)
        return cls(response["id"], resolved_base_url, resolved_token), response["created"]

    @classmethod
    def list(
        cls,
        tags: dict[str, str] | None = None,
        base_url: str | None = None,
        auth_token: str | None = None,
    ) -> list[SandboxInfo]:
        """A sandbox can drop out of this list on its own, not just from an
        explicit `stop()`/`snapshot()` call: if the daemon has
        `SANDKILN_AUTO_SUSPEND_TIMEOUT_SECS` configured, it pauses and
        snapshots an idle sandbox automatically — same effect as a manual
        `snapshot()`. Use `Sandbox.list_snapshots(source_sandbox_id=...)`
        to find out whether a sandbox id that's no longer listed here
        turned into a snapshot, and its resulting snapshot id."""
        resolved_base_url = resolve_base_url(base_url)
        resolved_token = resolve_auth_token(auth_token)
        query = urlencode({f"tag.{k}": v for k, v in (tags or {}).items()})
        path = f"/sandboxes?{query}" if query else "/sandboxes"
        response = request(resolved_base_url, "GET", path, resolved_token)
        return [
            SandboxInfo(
                id=summary["id"],
                created_at=datetime.fromtimestamp(summary["created_at_unix"], tz=timezone.utc),
                tags=summary["tags"],
                name=summary.get("name"),
            )
            for summary in response["sandboxes"]
        ]

    def run_command(
        self,
        command: str,
        args: list[str] | None = None,
        env: dict[str, str] | None = None,
        timeout: int | None = None,
    ) -> ExecResult:
        """`env` is merged on top of this sandbox's own create-time `env`
        (this wins on a key conflict) - omit it entirely to just use the
        sandbox's own defaults, unchanged.

        `timeout` is a wall-clock limit in whole seconds enforced inside the
        sandbox (at least 1, at most the daemon's `exec_timeout_secs`, which
        is also the default). On expiry the command's whole process group is
        killed and `SandkilnExecTimeoutError` is raised, carrying the output
        captured so far."""
        body: dict[str, object] = {"command": command, "args": args or []}
        if env is not None:
            body["env"] = env
        if timeout is not None:
            body["timeout_secs"] = timeout
        try:
            response = self._request("POST", f"/sandboxes/{self.id}/exec", body)
        except SandkilnApiError as error:
            timed_out = as_exec_timeout(error)
            if timed_out is None:
                raise
            raise timed_out from None
        return ExecResult(response["stdout"], response["stderr"], response["exit_code"])

    def read_file(self, path: str) -> bytes:
        response = self._request("POST", f"/sandboxes/{self.id}/read-file", {"path": path})
        return base64.b64decode(response["content_base64"])

    def write_file(self, path: str, content: str | bytes) -> None:
        raw = content.encode("utf-8") if isinstance(content, str) else content
        body = {"path": path, "content_base64": base64.b64encode(raw).decode("ascii")}
        self._request("POST", f"/sandboxes/{self.id}/write-file", body)

    def chmod(self, path: str, mode: int) -> None:
        """`mode` is raw permission bits (e.g. `0o644`), the same shape
        POSIX `chmod(2)` takes - not a symbolic string like the `chmod`
        shell command accepts."""
        self._request("POST", f"/sandboxes/{self.id}/chmod", {"path": path, "mode": mode})

    def chown(self, path: str, uid: int, gid: int) -> None:
        self._request("POST", f"/sandboxes/{self.id}/chown", {"path": path, "uid": uid, "gid": gid})

    def mkdir(self, path: str, parents: bool = False) -> None:
        """`parents=True` behaves like `mkdir -p` (creates missing parent
        directories, succeeds if the target already exists); `False`
        (the default) behaves like plain `mkdir` - fails if the parent is
        missing or the target already exists."""
        self._request("POST", f"/sandboxes/{self.id}/mkdir", {"path": path, "parents": parents})

    def rename(self, from_path: str, to_path: str) -> None:
        self._request("POST", f"/sandboxes/{self.id}/rename", {"from": from_path, "to": to_path})

    def copy(self, from_path: str, to_path: str) -> None:
        """A full byte-for-byte copy to a new path - `from_path` is left
        untouched, unlike `rename`."""
        self._request("POST", f"/sandboxes/{self.id}/copy", {"from": from_path, "to": to_path})

    def symlink(self, target: str, link_path: str) -> None:
        self._request("POST", f"/sandboxes/{self.id}/symlink", {"target": target, "link_path": link_path})

    def readlink(self, path: str) -> str:
        """The target a symlink points at, exactly as stored - not
        resolved/canonicalized."""
        response = self._request("POST", f"/sandboxes/{self.id}/readlink", {"path": path})
        return response["target"]

    def truncate(self, path: str, size: int) -> None:
        self._request("POST", f"/sandboxes/{self.id}/truncate", {"path": path, "size": size})

    def list_dir(self, path: str) -> list[DirEntry]:
        response = self._request("POST", f"/sandboxes/{self.id}/list-dir", {"path": path})
        return [
            DirEntry(
                name=e["name"],
                is_dir=e["is_dir"],
                is_symlink=e["is_symlink"],
                size=e["size"],
                mode=e["mode"],
                mtime=datetime.fromtimestamp(e["mtime_unix"], tz=timezone.utc),
            )
            for e in response["entries"]
        ]

    def mount(
        self,
        bucket: str,
        endpoint: str,
        access_key: str,
        secret_key: str,
        mount_path: str,
        read_only: bool = False,
    ) -> MountInfo:
        """Mounts an S3-compatible bucket into this sandbox at
        `mount_path` via `rclone mount` — ordinary `read_file()`/
        `write_file()` calls against that path read/write through to the
        bucket. `endpoint` is the full URL of the S3-compatible service
        (never defaulted to any particular provider, so the target is
        always explicit); `access_key`/`secret_key` are written into a
        `0600` rclone config file inside the guest, never passed as a
        command-line argument. Needs the optional FUSE kernel +
        rclone-injected rootfs setup described in `docs-site/self-hosting/manual-setup.mdx`;
        raises `SandkilnApiError` if the guest can't actually mount
        (missing FUSE support, bad credentials, unreachable endpoint).
        Not carried across `resume()`/`fork()`/a restored checkpoint —
        the mount is a live guest-side FUSE process, already captured by
        Firecracker's own snapshot mechanism along with everything else
        in guest memory, so nothing needs re-establishing."""
        body = {
            "bucket": bucket,
            "endpoint": endpoint,
            "access_key": access_key,
            "secret_key": secret_key,
            "mount_path": mount_path,
            "read_only": read_only,
        }
        response = self._request("POST", f"/sandboxes/{self.id}/mounts", body)
        return _mount_info_from_response(response)

    def list_mounts(self) -> list[MountInfo]:
        """Lists every remote-storage mount currently active in this
        sandbox."""
        response = self._request("GET", f"/sandboxes/{self.id}/mounts")
        return [_mount_info_from_response(m) for m in response["mounts"]]

    def unmount(self, mount_id: str) -> None:
        """Unmounts and tears down one remote-storage mount (see
        `mount()`'s returned/listed `id`). Best-effort on the guest side —
        a failed `umount` inside the guest is a loud warning in the
        daemon's own logs, not a failed request, since there's no useful
        way for a caller to retry a cleanup step that already removed
        this mount from the sandbox's tracked list."""
        self._request("DELETE", f"/sandboxes/{self.id}/mounts/{mount_id}")

    def stop(self, keep: bool | None = None) -> StopResult:
        """Stops this sandbox. By default (`keep` omitted, or `True`) this
        *preserves* its state: internally the daemon does what
        `Sandbox.snapshot()` does (pause, snapshot to disk, stop the VM)
        and reports the resulting snapshot id — "stop and come back
        later" is the default, not something you have to manage yourself.
        Resume it with `Sandbox.resume(snapshot_id)`, or find it again by
        name with `Sandbox.get_or_create(name=...)` if this sandbox had
        one.

        Pass `keep=False` for the old "just destroy it" behavior — no
        snapshot, nothing left behind — for a sandbox you genuinely never
        want back (e.g. a short-lived CI run)."""
        path = f"/sandboxes/{self.id}"
        if keep is not None:
            path += f"?{urlencode({'keep': 'true' if keep else 'false'})}"
        # `keep=False` gets a bare 204 back (no body) — `_http.request`
        # decodes that as `None`. Normalized here so callers get one
        # consistent return type regardless of which path the daemon took.
        response = self._request("DELETE", path)
        if response is None:
            return StopResult(kept=False, snapshot_id=None)
        return StopResult(kept=response["kept"], snapshot_id=response["snapshot_id"])

    def preview_url(self, port: int, path: str = "/", ttl_secs: int | None = None) -> str:
        """URL a browser can open directly to reach a server listening on
        `port` inside this sandbox, proxied through the daemon's
        `/sandboxes/:id/preview/:port` route.

        Asks the daemon for a short-lived signature
        (`POST /sandboxes/:id/preview-url`) bound to this sandbox and port
        and puts it in the URL as `?sk_sig=`: the caller of this URL is
        typically a browser tab or an `<iframe src=...>` embed, neither of
        which can attach an `Authorization` header, and the master token
        must not be put in a URL. The signature expires after `ttl_secs`
        (default 15 minutes, at most 24 hours), so open the URL soon or call
        this again. With no daemon auth the URL carries nothing.
        """
        if isinstance(port, bool) or not isinstance(port, int) or port < 1 or port > 65535:
            raise ValueError(f"invalid preview port: {port}")
        body: dict[str, object] = {"port": port}
        if ttl_secs is not None:
            body["ttl_secs"] = ttl_secs
        response = self._request("POST", f"/sandboxes/{self.id}/preview-url", body)
        return _preview_url(self._base_url, self.id, port, path, response)

    def tunnel(self, guest_port: int, local_port: int, local_host: str = "127.0.0.1") -> TunnelHandle:
        """Opens a local tunnel: code running inside this sandbox connects
        to `guest_port` and reaches whatever's listening on `local_port`
        on *this* machine — the reverse of `preview_url`, which exposes a
        port inside the sandbox outward. Returns a handle; call
        `.close()` when done forwarding.
        """
        return open_tunnel(self._base_url, self._auth_token, self.id, guest_port, local_port, local_host)

    def upload_dir(
        self, local_dir: str, remote_dir: str, exclude: Exclude | None = None, concurrency: int = DEFAULT_CONCURRENCY
    ) -> TransferResult:
        """Copies a local directory into the sandbox, keeping file modes and
        symlinks; files are sent `concurrency` at a time. `exclude` receives
        each entry's `/`-separated path relative to `local_dir` and skips it
        when it returns true. Returns a `TransferResult`."""
        return upload_dir(self, local_dir, remote_dir, exclude, concurrency)

    def download_dir(
        self, remote_dir: str, local_dir: str, exclude: Exclude | None = None, concurrency: int = DEFAULT_CONCURRENCY
    ) -> TransferResult:
        """Copies a directory out of the sandbox. The guest is untrusted:
        entry names that are not a single plain path component raise
        `ValueError`, and a symlink is only recreated when its target stays
        inside `local_dir` (others are listed in `TransferResult.skipped`), so
        a hostile guest cannot write outside `local_dir`."""
        return download_dir(self, remote_dir, local_dir, exclude, concurrency)

    def pty(self, cols: int = DEFAULT_COLS, rows: int = DEFAULT_ROWS) -> PtySession:
        """Opens a live interactive shell, unlike `run_command`'s one-shot
        request and response. Returns a `PtySession`: `send()` is stdin,
        `recv()` yields the shell's interleaved stdout and stderr as `bytes`.
        `cols`/`rows` size the terminal at session start; `PtySession.resize()`
        changes it later. Raises `SandkilnApiError` when the daemon refuses the
        session (unknown sandbox `404`, session cap `409`)."""
        connection = WebSocketConnection.connect(self._base_url, pty_path(self.id, cols, rows), self._auth_token)
        return PtySession(connection)

    def exec_stream(
        self,
        command: str,
        args: list[str] | None = None,
        env: dict[str, str] | None = None,
        timeout: int | None = None,
        stdin: bool = False,
    ) -> str:
        """Starts `command` detached and returns a session id immediately,
        unlike `run_command`, which waits. Output is captured from the moment
        it starts whether or not anything is attached; `attach_logs(id)` gives
        the full history plus a live tail. Not carried across
        `resume()`/`fork()`. `env` is merged over the sandbox's own.

        `timeout` (whole seconds, 1 to 604800) makes the guest kill the
        process after that long: its process group gets SIGTERM, then SIGKILL
        2 seconds later, and the session ends with `timed_out` set. No limit
        when omitted; a guest agent older than process control ignores it.
        `stdin=True` gives the process a stdin pipe for
        `write_exec_stream_stdin()`; it reads `/dev/null` otherwise. Stop one
        early with `kill_exec_stream()`."""
        body: dict[str, object] = {"command": command, "args": args or []}
        if env is not None:
            body["env"] = env
        if timeout is not None:
            body["timeout_secs"] = timeout
        if stdin:
            body["stdin"] = True
        return self._request("POST", f"/sandboxes/{self.id}/exec-stream", body)["id"]

    def kill_exec_stream(self, session_id: str, signal: str | None = None, grace: int | None = None) -> KillResult:
        """Stops an `exec_stream()` session: sends `signal` (`"term"` by
        default, or `"kill"`, `"int"`, `"hup"`) to its whole process group,
        waits for it to end and, if a catchable signal was ignored for `grace`
        seconds (default 2, at most 60, `0` never escalates), follows with
        SIGKILL. Safe to repeat: a session that already ended reports
        `signaled=False`. Raises `SandkilnApiError` with status 404 for an
        unknown session and 409 when the guest no longer has it running (or
        its agent predates process control)."""
        return kill_result_from_body(self._request("DELETE", kill_path(self.id, session_id, signal, grace)))

    def write_exec_stream_stdin(self, session_id: str, data: bytes | str, close: bool = False) -> int:
        """Writes to the stdin of an `exec_stream(stdin=True)` session: a
        `str` as UTF-8 (add your own newline), `bytes` as they are, at most 1
        MiB per call. `close=True` closes the pipe afterwards, which is how a
        program like `cat` learns the input is over. Returns the number of
        bytes accepted. Raises `SandkilnApiError` with status 409 when the
        session was not started with stdin, has exited, or its input is
        already closed, and 429 when the process is not reading and the
        buffer is full."""
        return self._request("POST", stdin_path(self.id, session_id), stdin_body(data, close))["written"]

    def close_exec_stream_stdin(self, session_id: str) -> None:
        """Closes an `exec_stream(stdin=True)` session's stdin without writing."""
        self._request("POST", stdin_path(self.id, session_id), stdin_body(None, True))

    def list_exec_streams(self) -> list[ExecStreamSession]:
        """Every streamed background exec session tracked against this
        sandbox, running or finished (`exit_code` is `None` while running)."""
        response = self._request("GET", f"/sandboxes/{self.id}/exec-stream")
        return [exec_stream_session_from_body(s) for s in response["sessions"]]

    def attach_logs(self, session_id: str) -> LogStream:
        """Attaches to an `exec_stream()` session: replays everything
        captured so far, then live-tails new output, whether or not the
        process has finished. The daemon buffers, so attaching again later
        replays the same history. Returns a `LogStream`."""
        return LogStream(WebSocketConnection.connect(self._base_url, logs_path(self.id, session_id), self._auth_token))

    def snapshot(self) -> str:
        """Saves this sandbox's full state (memory + disk) to disk and
        stops it, returning a snapshot id. The sandbox itself stops
        existing — call `Sandbox.resume` or `Sandbox.fork` on the
        returned id to boot from it again.

        The daemon can also do this on its own, without this method ever
        being called, if `SANDKILN_AUTO_SUSPEND_TIMEOUT_SECS` is
        configured and this sandbox goes idle past that timeout — see
        `Sandbox.list_snapshots`."""
        response = self._request("POST", f"/sandboxes/{self.id}/snapshot")
        return response["snapshot_id"]

    @classmethod
    def resume(cls, snapshot_id: str, base_url: str | None = None, auth_token: str | None = None) -> "Sandbox":
        """Boots a new sandbox from a snapshot, consuming it — the
        snapshot is gone afterward, and the new sandbox owns its state
        outright, the same as one from `Sandbox.create`. Use
        `Sandbox.fork` instead to boot from the same snapshot more than
        once."""
        resolved_base_url = resolve_base_url(base_url)
        resolved_token = resolve_auth_token(auth_token)
        response = request(resolved_base_url, "POST", f"/snapshots/{snapshot_id}/resume", resolved_token)
        return cls(response["id"], resolved_base_url, resolved_token)

    @classmethod
    def fork(cls, snapshot_id: str, base_url: str | None = None, auth_token: str | None = None) -> "Sandbox":
        """Boots a new sandbox from a snapshot *without* consuming it, so
        the same snapshot can be forked or resumed again later — the
        building block for starting parallel branches off one prepared
        environment without repeating its setup cost.

        Only one live sandbox forked from a given snapshot may exist at a
        time: a fork reopens the exact rootfs file the snapshot recorded
        (and, if the original sandbox was networked, the exact tap device
        — its guest IP/MAC were frozen in at that sandbox's original
        boot), so two live forks at once would mean either two VMs
        writing the same disk image or two guests colliding on one
        IP/MAC. A second `fork()` call while an earlier fork is still
        running raises `SandkilnApiError` with status 409 until that one
        is stopped."""
        resolved_base_url = resolve_base_url(base_url)
        resolved_token = resolve_auth_token(auth_token)
        response = request(resolved_base_url, "POST", f"/snapshots/{snapshot_id}/fork", resolved_token)
        return cls(response["id"], resolved_base_url, resolved_token)

    @classmethod
    def list_snapshots(
        cls,
        source_sandbox_id: str | None = None,
        base_url: str | None = None,
        auth_token: str | None = None,
    ) -> list[SnapshotInfo]:
        """Lists snapshots. `source_sandbox_id` narrows this to the (at
        most one) snapshot taken from that original sandbox id — the way
        to go from "the sandbox id I had" to "the snapshot it became"
        after a manual `snapshot()` or the daemon's auto-suspend made it
        disappear from `Sandbox.list()`. Omitted, this lists every
        snapshot."""
        resolved_base_url = resolve_base_url(base_url)
        resolved_token = resolve_auth_token(auth_token)
        query = urlencode({"source_sandbox_id": source_sandbox_id}) if source_sandbox_id else ""
        path = f"/snapshots?{query}" if query else "/snapshots"
        response = request(resolved_base_url, "GET", path, resolved_token)
        return [
            SnapshotInfo(
                id=summary["id"],
                source_sandbox_id=summary["source_sandbox_id"],
                created_at=datetime.fromtimestamp(summary["created_at_unix"], tz=timezone.utc),
                tags=summary["tags"],
                forked_into=summary["forked_into"],
                name=summary.get("name"),
            )
            for summary in response["snapshots"]
        ]

    def _request(self, method: str, path: str, body=None):
        return request(self._base_url, method, path, self._auth_token, body)
