"""Bounded Docker/runsc runtime helpers for the Python sandbox supervisor.

Container flags, request validation, output capping and the docker CLI
wrappers live here so the supervisor only owns lifecycle, slots and health.
Every command and pipe read is bounded; nothing from a request reaches argv.
"""
from __future__ import annotations

import argparse
import base64
import binascii
import json
import os
import re
import select
import subprocess
import threading
import time
import unicodedata
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from python_sandbox_policy import (
    container_network_flags,
    validate_fixed_policy,
    validate_host_public_ips,
)

PROTOCOL_VERSION = 1
MAX_REQUEST_LINE_BYTES = 512 * 1024
MAX_CONNECTIONS = 8
REQUEST_READ_TIMEOUT_SECS = 2.0
RESPONSE_WRITE_TIMEOUT_SECS = 5.0
DIAGNOSTIC_OUTPUT_CAP = 64 * 1024
DOCKER_VERIFY_CAP = 4096
# Static container flags. Nothing from a request can alter this list.
# No `--rm`: the container must survive its own exit so the supervisor can
# inspect State (ExitCode/OOMKilled/Error) before the explicit rm -f and
# absence confirmation. User stderr and the docker CLI exit code are never
# trusted to classify a runtime failure.
CONTAINER_FLAGS = (
    "--runtime=runsc",
    "--pull=never",
    "--label=maksut.python_sandbox=1",
    "--log-driver=none",
    "--read-only",
    "--cap-drop=ALL",
    "--security-opt=no-new-privileges",
    "--user=65534:65534",
    "--cpus=1",
    "--memory=512m",
    "--memory-swap=512m",
    "--pids-limit=64",
    "--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=64m,mode=1777",
)
PYTHON_COMMAND = ("python3", "-I", "-B", "/opt/maksut/runner.py")
ARTIFACT_MARKER = b"__MAKSUT_ARTIFACTS_V1__:"
_MARKER_DELIMITED = b"\n" + ARTIFACT_MARKER
_MAX_MARKER_HOLD = len(_MARKER_DELIMITED) - 1
MAX_ARTIFACTS = 3
MAX_ARTIFACT_FILE_BYTES = 4 * 1024 * 1024
MAX_ARTIFACT_TOTAL_BYTES = 6 * 1024 * 1024
MAX_ARTIFACT_WIRE_BYTES = 10 * 1024 * 1024
MAX_ARTIFACT_NAME_CHARS = 80
ALLOWED_ARTIFACT_EXTENSIONS = frozenset(
    {
        "png",
        "jpg",
        "jpeg",
        "webp",
        "gif",
        "pdf",
        "csv",
        "txt",
        "json",
        "svg",
        "xlsx",
        "docx",
        "zip",
    }
)
REQUEST_KEYS = frozenset({"version", "request_id", "chat_id", "user_id", "code"})
OPTIONAL_REQUEST_KEYS = frozenset({"public_egress"})
REQUEST_ID_RE = re.compile(r"^[A-Za-z0-9_-]{1,128}$")
CONTAINER_NAME_RE = re.compile(r"^maksut-python-[0-9a-f]{24}$")
IMAGE_ID_RE = re.compile(r"^sha256:[0-9a-f]{64}$")
IMAGE_DIGEST_RE = re.compile(
    r"^(?:[A-Za-z0-9.-]+(?::[0-9]+)?/)?[A-Za-z0-9._/-]+@sha256:[0-9a-f]{64}$"
)
NO_SUCH_OBJECT_RE = re.compile(
    r"(?im)^\s*(?:error(?: response from daemon)?:\s*)?"
    r"no such (?:object|container):\s*\S"
)
MAX_SWEEP_CONTAINERS = 32
STATIC_CATEGORIES = (
    "ok",
    "nonzero_exit",
    "timeout",
    "memory_limit",
    "output_limit",
    "startup_failed",
    "unhealthy",
    "rate_limited",
)


@dataclass(frozen=True)
class Config:
    socket_path: Path
    docker_bin: str
    image: str
    max_slots: int = 2
    wall_deadline_secs: float = 20.0
    max_code_bytes: int = 32 * 1024
    max_output_bytes: int = 32 * 1024
    probe_timeout_secs: float = 3.0
    recovery_interval_secs: float = 30.0
    reaper_interval_secs: float = 5.0
    socket_mode: int = 0o660
    public_egress: bool = False
    host_public_ips: tuple[str, ...] = ()
    nft_bin: str = "nft"

    @property
    def resolv_conf_path(self) -> Path:
        return self.socket_path.parent / "resolv.conf"

    def validate(self) -> None:
        if not self.image.strip():
            raise ValueError("image must not be blank")
        if not (
            IMAGE_ID_RE.fullmatch(self.image)
            or IMAGE_DIGEST_RE.fullmatch(self.image)
        ):
            raise ValueError(
                "image must be digest-pinned: sha256:<64 hex> or name@sha256:<64 hex>"
            )
        if not self.docker_bin.strip():
            raise ValueError("docker binary must not be blank")
        if not self.nft_bin.strip():
            raise ValueError("nft binary must not be blank")
        if self.public_egress:
            try:
                validate_fixed_policy()
                if not self.host_public_ips:
                    raise ValueError(
                        "public_egress requires explicit non-empty host_public_ips"
                    )
                container_network_flags(True, str(self.resolv_conf_path))
            except ValueError as error:
                raise ValueError(str(error)) from error
        try:
            validate_host_public_ips(self.host_public_ips)
        except ValueError as error:
            raise ValueError(str(error)) from error
        if not 1 <= self.max_slots <= 8:
            raise ValueError("max_slots must be between 1 and 8")
        if not 1 <= self.wall_deadline_secs <= 30:
            raise ValueError("wall_deadline_secs must be between 1 and 30")
        if not 1024 <= self.max_code_bytes <= 32 * 1024:
            raise ValueError("max_code_bytes must be between 1024 and 32768")
        if not 1024 <= self.max_output_bytes <= 32 * 1024:
            raise ValueError("max_output_bytes must be between 1024 and 32768")
        if not 0.2 <= self.probe_timeout_secs <= 10:
            raise ValueError("probe_timeout_secs must be between 0.2 and 10")
        if not 1 <= self.recovery_interval_secs <= 600:
            raise ValueError("recovery_interval_secs must be between 1 and 600")
        if not 0.1 <= self.reaper_interval_secs <= 300:
            raise ValueError("reaper_interval_secs must be between 0.1 and 300")

    @classmethod
    def from_args(cls, argv: list[str] | None = None) -> "Config":
        parser = argparse.ArgumentParser(description="Maksut Python sandbox supervisor")
        parser.add_argument("--socket", required=True)
        parser.add_argument("--image", required=True)
        parser.add_argument("--docker-bin", default="/usr/bin/docker")
        parser.add_argument("--max-slots", type=int, default=2)
        parser.add_argument("--wall-deadline-secs", type=float, default=20.0)
        parser.add_argument("--max-code-bytes", type=int, default=32 * 1024)
        parser.add_argument("--max-output-bytes", type=int, default=32 * 1024)
        parser.add_argument("--probe-timeout-secs", type=float, default=3.0)
        parser.add_argument("--recovery-interval-secs", type=float, default=30.0)
        parser.add_argument("--reaper-interval-secs", type=float, default=5.0)
        parser.add_argument("--socket-mode", type=lambda raw: int(raw, 8), default=0o660)
        default_public = os.environ.get(
            "MAKSUT_SANDBOX_PUBLIC_EGRESS", ""
        ).strip().lower() in ("1", "true", "yes", "on")
        parser.add_argument(
            "--public-egress",
            action=argparse.BooleanOptionalAction,
            default=default_public,
            help="Enable the dedicated public-only TCP/UDP egress network and firewall policy.",
        )
        parser.add_argument(
            "--host-public-ip",
            action="append",
            default=None,
            help="Public IPv4 address of this host to deny before public egress allow.",
        )
        parser.add_argument("--nft-bin", default="nft")
        args = parser.parse_args(argv)
        env_host_ips = [
            part
            for part in re.split(
                r"[\s,]+",
                os.environ.get("MAKSUT_SANDBOX_HOST_PUBLIC_IPS", "").strip(),
            )
            if part
        ]
        host_public_ips = tuple(
            args.host_public_ip
            if args.host_public_ip is not None
            else env_host_ips
        )
        config = cls(
            socket_path=Path(args.socket),
            docker_bin=args.docker_bin,
            image=args.image,
            max_slots=args.max_slots,
            wall_deadline_secs=args.wall_deadline_secs,
            max_code_bytes=args.max_code_bytes,
            max_output_bytes=args.max_output_bytes,
            probe_timeout_secs=args.probe_timeout_secs,
            recovery_interval_secs=args.recovery_interval_secs,
            reaper_interval_secs=args.reaper_interval_secs,
            socket_mode=args.socket_mode,
            public_egress=args.public_egress,
            host_public_ips=host_public_ips,
            nft_bin=args.nft_bin,
        )
        config.validate()
        return config


@dataclass
class Capture:
    """Shared bounded output accumulator for the stdout/stderr readers.

    User stdout before the artifact marker shares the normal output cap with
    stderr. Once the marker line starts, the remaining stdout goes into a
    separate bounded artifact buffer so large artifact frames never count as
    user output or trigger `output_limit`.
    """

    cap: int
    buffer_out: bytearray = field(default_factory=bytearray)
    buffer_err: bytearray = field(default_factory=bytearray)
    artifact_buf: bytearray = field(default_factory=bytearray)
    total: int = 0
    limit_hit: bool = False
    artifact_overflow: bool = False
    marker_seen: bool = False
    lock: threading.Lock = field(default_factory=threading.Lock)
    limit_event: threading.Event = field(default_factory=threading.Event)
    _stdout_pending: bytearray = field(default_factory=bytearray)
    _stdout_received: int = 0

    def _append_capped_locked(self, sink: bytearray, data: bytes) -> None:
        if not data or self.limit_hit:
            return
        remaining = self.cap - self.total
        if len(data) > remaining:
            if remaining > 0:
                sink.extend(data[:remaining])
            self.total = self.cap
            self.limit_hit = True
            self.limit_event.set()
            return
        sink.extend(data)
        self.total += len(data)

    def _append_artifact_locked(self, chunk: bytes) -> None:
        if not chunk or self.artifact_overflow:
            return
        if len(self.artifact_buf) + len(chunk) > MAX_ARTIFACT_WIRE_BYTES:
            self.artifact_overflow = True
            self.artifact_buf.clear()
            return
        self.artifact_buf.extend(chunk)

    @staticmethod
    def _find_marker(data: bytes, base_offset: int) -> tuple[int, int] | None:
        found: tuple[int, int] | None = None
        if base_offset == 0 and data.startswith(ARTIFACT_MARKER):
            found = (0, len(ARTIFACT_MARKER))
        index = data.find(_MARKER_DELIMITED)
        if index != -1 and (found is None or index < found[0]):
            found = (index, index + len(_MARKER_DELIMITED))
        return found

    @staticmethod
    def _marker_hold(data: bytes, base_offset: int) -> int:
        limit = min(len(data), _MAX_MARKER_HOLD)
        for size in range(limit, 0, -1):
            suffix = data[-size:]
            if _MARKER_DELIMITED.startswith(suffix):
                return size
            if (
                base_offset == 0
                and size == len(data)
                and ARTIFACT_MARKER.startswith(suffix)
            ):
                return size
        return 0

    def _add_stdout_locked(self, chunk: bytes) -> None:
        if self.marker_seen:
            self._append_artifact_locked(chunk)
            return
        if self.limit_hit:
            return
        base_offset = self._stdout_received - len(self._stdout_pending)
        data = bytes(self._stdout_pending) + chunk
        self._stdout_received += len(chunk)
        marker = self._find_marker(data, base_offset)
        if marker is not None:
            start, end = marker
            self._stdout_pending.clear()
            self._append_capped_locked(self.buffer_out, data[:start])
            self.marker_seen = True
            if not self.limit_hit:
                self._append_artifact_locked(data[end:])
            return
        hold = self._marker_hold(data, base_offset)
        if hold:
            self._append_capped_locked(self.buffer_out, data[:-hold])
            self._stdout_pending = bytearray(data[-hold:])
        else:
            self._stdout_pending.clear()
            self._append_capped_locked(self.buffer_out, data)

    def _flush_pending_locked(self) -> None:
        if not self._stdout_pending:
            return
        data = bytes(self._stdout_pending)
        self._stdout_pending.clear()
        if not self.marker_seen and not self.limit_hit:
            self._append_capped_locked(self.buffer_out, data)

    def add(self, sink: bytearray, chunk: bytes) -> None:
        if not chunk:
            return
        if sink is self.buffer_out:
            with self.lock:
                self._add_stdout_locked(chunk)
            return
        with self.lock:
            self._append_capped_locked(sink, chunk)

    def finish_stdout(self) -> None:
        with self.lock:
            self._flush_pending_locked()

    def snapshot(self) -> tuple[bytes, bytes, bool]:
        with self.lock:
            self._flush_pending_locked()
            return bytes(self.buffer_out), bytes(self.buffer_err), self.limit_hit

    def artifact_bytes(self) -> bytes | None:
        with self.lock:
            self._flush_pending_locked()
            if self.artifact_overflow or not self.marker_seen:
                return None
            return bytes(self.artifact_buf)


def validate_request(value: Any, max_code_bytes: int) -> dict[str, Any] | None:
    """Returns the request or None for any schema violation."""
    if not isinstance(value, dict):
        return None
    keys = set(value.keys())
    if not REQUEST_KEYS <= keys or not keys <= REQUEST_KEYS | OPTIONAL_REQUEST_KEYS:
        return None
    if "public_egress" in value and not isinstance(value.get("public_egress"), bool):
        return None
    version = value.get("version")
    if isinstance(version, bool) or not isinstance(version, int) or version != PROTOCOL_VERSION:
        return None
    request_id = value.get("request_id")
    if not isinstance(request_id, str) or not REQUEST_ID_RE.match(request_id):
        return None
    for key in ("chat_id", "user_id"):
        number = value.get(key)
        if isinstance(number, bool) or not isinstance(number, int):
            return None
        if not -(2**63) <= number <= 2**63 - 1:
            return None
    code = value.get("code")
    if not isinstance(code, str):
        return None
    try:
        code_size = len(code.encode("utf-8"))
    except UnicodeEncodeError:
        return None
    if code_size > max_code_bytes:
        return None
    return value


def response_frame(
    request_id: str,
    category: str,
    exit_code: int | None = None,
    stdout: str = "",
    stderr: str = "",
    truncated: bool = False,
    artifacts: list[dict[str, str]] | None = None,
) -> dict[str, Any]:
    if category not in STATIC_CATEGORIES:
        category = "unhealthy"
    frame: dict[str, Any] = {
        "version": PROTOCOL_VERSION,
        "request_id": request_id,
        "category": category,
        "exit_code": exit_code,
        "stdout": stdout,
        "stderr": stderr,
        "truncated": truncated,
    }
    if category == "ok" and artifacts:
        frame["artifacts"] = artifacts
    return frame


def _valid_artifact_name(name: object) -> str | None:
    if not isinstance(name, str) or not name:
        return None
    if len(name) > MAX_ARTIFACT_NAME_CHARS or name != name.strip():
        return None
    if "/" in name or "\\" in name or ".." in name:
        return None
    for ch in name:
        if unicodedata.category(ch) in ("Cc", "Cf", "Cs"):
            return None
    if "." not in name:
        return None
    extension = name.rsplit(".", 1)[1].lower()
    if extension not in ALLOWED_ARTIFACT_EXTENSIONS:
        return None
    return name


def parse_artifacts(raw: bytes) -> list[dict[str, str]]:
    """Strictly validates the single-line JSON artifact frame from the runner."""
    if not isinstance(raw, (bytes, bytearray)) or not raw:
        return []
    # Bound JSON container/separator counts before materializing Python objects
    # so a hostile stdout frame cannot expand 10 MiB into hundreds of MiB.
    if raw.count(b"{") > 64 or raw.count(b"[") > 64 or raw.count(b",") > 256:
        return []
    try:
        document = json.loads(raw)
    except (ValueError, UnicodeDecodeError, RecursionError):
        return []
    if not isinstance(document, dict):
        return []
    files = document.get("files")
    if not isinstance(files, list) or len(files) > MAX_ARTIFACTS:
        return []
    artifacts: list[dict[str, str]] = []
    total = 0
    max_encoded = ((MAX_ARTIFACT_FILE_BYTES + 2) // 3) * 4
    for entry in files:
        if not isinstance(entry, dict):
            return []
        name = _valid_artifact_name(entry.get("name"))
        if name is None:
            return []
        data_b64 = entry.get("data_b64")
        if not isinstance(data_b64, str) or len(data_b64) > max_encoded:
            return []
        try:
            payload = base64.b64decode(data_b64.encode("ascii"), validate=True)
        except (ValueError, binascii.Error, UnicodeEncodeError):
            return []
        payload_len = len(payload)
        del payload
        if payload_len > MAX_ARTIFACT_FILE_BYTES:
            return []
        total += payload_len
        if total > MAX_ARTIFACT_TOTAL_BYTES:
            return []
        artifacts.append({"name": name, "data_b64": data_b64})
    return artifacts


def decode_bounded(data: bytes, cap: int) -> tuple[str, bool]:
    text = data.decode("utf-8", errors="replace")
    encoded = text.encode("utf-8")
    if len(encoded) <= cap:
        return text, False
    out: list[str] = []
    used = 0
    for ch in text:
        size = len(ch.encode("utf-8"))
        if used + size > cap:
            break
        out.append(ch)
        used += size
    return "".join(out), True


def read_bounded_pipe(
    stream: Any,
    capture: Capture,
    sink: bytearray,
    done: threading.Event,
    stop: threading.Event | None = None,
) -> None:
    """Drains one child pipe into the shared cap; stops at the cap or on stop.

    With a stop event the reader polls the descriptor in short slices so the
    supervisor can join it before closing the stream, even when a descendant
    still holds the pipe open.
    """
    try:
        fd = stream.fileno()
        while not capture.limit_hit and not (stop is not None and stop.is_set()):
            if stop is not None:
                try:
                    ready, _, _ = select.select([fd], [], [], 0.05)
                except (OSError, ValueError):
                    break
                if not ready:
                    continue
                if stop.is_set():
                    break
            try:
                chunk = os.read(fd, 4096)
            except OSError:
                break
            if not chunk:
                break
            capture.add(sink, chunk)
    finally:
        if sink is capture.buffer_out:
            capture.finish_stdout()
        done.set()


def _drain_raw(stream: Any, sink: bytearray, cap: int) -> None:
    """Drains a pipe to EOF while keeping at most `cap` bytes.

    Continuing to read after the cap prevents a chatty child from blocking on
    a full pipe and timing out the bounded docker command.
    """
    try:
        fd = stream.fileno()
        while True:
            chunk = os.read(fd, 4096)
            if not chunk:
                return
            room = cap - len(sink)
            if room > 0:
                sink.extend(chunk[:room])
    except OSError:
        return


def run_bounded(
    binary: str,
    args: list[str],
    deadline: float,
    cap: int,
    stdin_bytes: bytes | None = None,
) -> tuple[int, bytes, bytes] | None:
    """Runs one command within the shared monotonic deadline and byte cap."""
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        return None
    return run_command(
        binary,
        args,
        remaining,
        stdin_bytes=stdin_bytes,
        cap=cap,
    )


def run_command(
    docker_bin: str,
    args: list[str],
    timeout: float,
    stdin_bytes: bytes | None = None,
    cap: int = DIAGNOSTIC_OUTPUT_CAP,
) -> tuple[int, bytes, bytes] | None:
    """Runs one docker CLI command with a hard timeout and bounded capture."""
    if timeout <= 0:
        return None
    try:
        proc = subprocess.Popen(
            [docker_bin, *args],
            stdin=subprocess.PIPE if stdin_bytes is not None else subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
        )
    except (OSError, ValueError):
        return None
    out = bytearray()
    err = bytearray()
    readers: list[threading.Thread] = []
    for stream, sink in ((proc.stdout, out), (proc.stderr, err)):
        if stream is None:
            continue
        thread = threading.Thread(
            target=_drain_raw, args=(stream, sink, cap), daemon=True
        )
        thread.start()
        readers.append(thread)
    if stdin_bytes is not None and proc.stdin is not None:
        def feed() -> None:
            try:
                proc.stdin.write(stdin_bytes)
                proc.stdin.close()
            except (BrokenPipeError, OSError, ValueError):
                pass

        threading.Thread(target=feed, daemon=True).start()
    timed_out = False
    try:
        proc.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        proc.kill()
        try:
            proc.wait(timeout=0.5)
        except subprocess.TimeoutExpired:
            pass
    for thread in readers:
        thread.join(timeout=0.2)
    for stream in (proc.stdin, proc.stdout, proc.stderr):
        if stream is not None:
            try:
                stream.close()
            except OSError:
                pass
    if timed_out:
        return None
    return proc.returncode if proc.returncode is not None else -1, bytes(out), bytes(err)


def probe_runtime(docker_bin: str, image: str, timeout: float) -> bool:
    """Checks docker, the runsc runtime registration and the pinned image."""
    start = time.monotonic()
    info = run_command(
        docker_bin,
        [
            "info",
            "--format",
            '{{range $name, $runtime := .Runtimes}}{{if eq $name "runsc"}}yes{{end}}{{end}}',
        ],
        timeout=timeout,
        cap=DOCKER_VERIFY_CAP,
    )
    if info is None or info[0] != 0 or info[1].strip() != b"yes":
        return False
    remaining = timeout - (time.monotonic() - start)
    if remaining <= 0:
        return False
    return image_digest_matches(docker_bin, image, remaining)


def image_digest_matches(docker_bin: str, image: str, timeout: float) -> bool:
    """Checks that the local image still resolves to the configured digest."""
    if IMAGE_ID_RE.fullmatch(image):
        inspected = run_command(
            docker_bin,
            ["image", "inspect", "--format", "{{.Id}}", image],
            timeout=timeout,
            cap=DOCKER_VERIFY_CAP,
        )
        return (
            inspected is not None
            and inspected[0] == 0
            and inspected[1].decode("utf-8", errors="replace").strip() == image
        )
    if not IMAGE_DIGEST_RE.fullmatch(image):
        return False
    inspected = run_command(
        docker_bin,
        ["image", "inspect", "--format", "{{json .RepoDigests}}", image],
        timeout=timeout,
        cap=DOCKER_VERIFY_CAP,
    )
    if inspected is None or inspected[0] != 0:
        return False
    try:
        digests = json.loads(inspected[1].decode("utf-8", errors="replace") or "[]")
    except ValueError:
        return False
    return (
        isinstance(digests, list)
        and all(isinstance(item, str) for item in digests)
        and image in digests
    )


def list_containers(docker_bin: str, timeout: float) -> list[str] | None:
    """Lists `maksut-python-*` containers, failing closed when the bound is exceeded.

    The name filter also finds containers left by an earlier supervisor build
    that did not yet carry the label. More than MAX_SWEEP_CONTAINERS distinct
    names returns None so callers never treat a truncated listing as complete.
    """
    result = run_command(
        docker_bin,
        [
            "ps",
            "-a",
            "--filter",
            "name=maksut-python-",
            "--format",
            "{{.Names}}",
        ],
        timeout=timeout,
        cap=DIAGNOSTIC_OUTPUT_CAP,
    )
    if result is None or result[0] != 0:
        return None
    names: list[str] = []
    for line in result[1].decode("utf-8", errors="replace").splitlines():
        name = line.strip()
        if CONTAINER_NAME_RE.match(name) and name not in names:
            names.append(name)
            if len(names) > MAX_SWEEP_CONTAINERS:
                return None
    return names


def is_no_such_object(stderr: bytes) -> bool:
    """True only for Docker's missing-container answers, never socket errors."""
    return bool(
        NO_SUCH_OBJECT_RE.search(stderr.decode("utf-8", errors="replace"))
    )


def inspect_container_state(
    docker_bin: str, name: str, timeout: float
) -> tuple[str, dict[str, Any] | None]:
    """Reads Docker's authoritative container State before destruction.

    Returns ("ok", state), ("missing", None) when no container exists, or
    ("error", None) when the daemon could not be queried or the JSON is
    invalid. Raw docker stderr is never exposed to callers.
    """
    inspect = run_command(
        docker_bin,
        ["inspect", "--type", "container", "--format", "{{json .State}}", name],
        timeout=timeout,
        cap=DOCKER_VERIFY_CAP,
    )
    if inspect is None:
        return "error", None
    code, stdout, stderr = inspect
    if code != 0:
        if is_no_such_object(stderr):
            return "missing", None
        return "error", None
    try:
        state = json.loads(stdout.decode("utf-8", errors="replace") or "{}")
    except ValueError:
        return "error", None
    if not isinstance(state, dict):
        return "error", None
    return "ok", state


def destroy_container(docker_bin: str, name: str, timeout: float) -> bool:
    """Destroys the container and confirms it is gone via docker inspect."""
    deadline = time.monotonic() + timeout
    remove_budget = max(0.05, (deadline - time.monotonic()) * 0.6)
    run_command(docker_bin, ["rm", "-f", name], timeout=remove_budget, cap=DOCKER_VERIFY_CAP)
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        return False
    inspect = run_command(
        docker_bin,
        ["inspect", "--type", "container", name],
        timeout=remaining,
        cap=DOCKER_VERIFY_CAP,
    )
    if inspect is None:
        return False
    code, _, stderr = inspect
    if code == 0:
        return False
    return is_no_such_object(stderr)
