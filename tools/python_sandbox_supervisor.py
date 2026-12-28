#!/usr/bin/env python3
"""Host-side supervisor for Maksut's disposable Python sandbox.

The bot container holds no Docker socket and no runsc. It sends one bounded
NDJSON request over a dedicated Unix socket; this process runs exactly one new
gVisor (`runsc`) OCI container per request, feeds the code to
`python3 -I -B /opt/maksut/runner.py` on stdin, returns only a bounded
static-category result with validated artifacts, and destroys the container
before reporting or freeing the execution slot.

No request field selects the image, runtime, mounts, environment, timeout, or
container name. Raw runtime errors never cross the socket.
"""
from __future__ import annotations

import asyncio
import json
import os
import signal
import subprocess
import sys
import threading
import time
import uuid
from pathlib import Path
from typing import Any, Awaitable, Callable

_TOOLS_DIR = str(Path(__file__).resolve().parent)
if _TOOLS_DIR not in sys.path:
    sys.path.insert(0, _TOOLS_DIR)

from python_sandbox_network import (  # noqa: E402
    ensure_egress,
    verify_egress,
)
from python_sandbox_policy import container_network_flags  # noqa: E402
from python_sandbox_runtime import (  # noqa: E402
    CONTAINER_FLAGS,
    MAX_CONNECTIONS,
    MAX_REQUEST_LINE_BYTES,
    PYTHON_COMMAND,
    REQUEST_READ_TIMEOUT_SECS,
    RESPONSE_WRITE_TIMEOUT_SECS,
    Capture,
    Config,
    decode_bounded,
    destroy_container,
    inspect_container_state,
    list_containers,
    parse_artifacts,
    probe_runtime,
    read_bounded_pipe,
    response_frame,
    validate_request,
)


def log(message: str) -> None:
    print(f"python-sandbox: {message}", file=sys.stderr, flush=True)


class Supervisor:
    def __init__(self, config: Config) -> None:
        config.validate()
        self.config = config
        self.healthy = False
        self.busy = 0
        self.connections = 0
        self.recovery_generation = 0
        self.orphans: set[str] = set()
        self.slot_orphans: set[str] = set()
        self.active: set[str] = set()
        self.last_probe = float("-inf")
        self.state_lock = threading.Lock()
        self.server: asyncio.AbstractServer | None = None
        self.slot_lock = asyncio.Lock()
        self.recovery_lock = asyncio.Lock()
        self._reaper_task: asyncio.Task[Any] | None = None

    @staticmethod
    def _remaining(deadline: float) -> float:
        return max(0.0, deadline - time.monotonic())

    @staticmethod
    def _guard_deadline(deadline: float) -> float:
        """Reserves half of the remaining budget for cleanup after guard."""
        now = time.monotonic()
        remaining = deadline - now
        if remaining <= 0:
            return deadline
        return now + remaining / 2.0

    async def _acquire_lock(self, lock: asyncio.Lock, deadline: float) -> bool:
        remaining = self._remaining(deadline)
        if remaining <= 0:
            return False
        try:
            await asyncio.wait_for(lock.acquire(), timeout=remaining)
            return True
        except TimeoutError:
            return False

    async def _bounded(
        self,
        deadline: float,
        factory: Callable[[float], Awaitable[bool]],
    ) -> bool:
        remaining = self._remaining(deadline)
        if remaining <= 0:
            return False
        try:
            return await asyncio.wait_for(factory(remaining), timeout=remaining)
        except TimeoutError:
            return False

    # ---- health ---------------------------------------------------------

    async def _probe_runtime(self, timeout: float) -> bool:
        if timeout <= 0:
            return False
        return await asyncio.to_thread(
            probe_runtime, self.config.docker_bin, self.config.image, timeout
        )

    async def probe(self, timeout: float | None = None) -> bool:
        budget = timeout if timeout is not None else self.config.probe_timeout_secs
        deadline = time.monotonic() + budget
        if self.config.public_egress:
            if not await self._bounded(deadline, self._ensure_egress):
                return False
        return await self._bounded(deadline, self._probe_runtime)

    async def _ensure_egress(self, timeout: float | None = None) -> bool:
        budget = timeout if timeout is not None else self.config.probe_timeout_secs
        if budget <= 0:
            return False
        return await asyncio.to_thread(
            ensure_egress,
            self.config.docker_bin,
            self.config.nft_bin,
            budget,
            self.config.host_public_ips,
            str(self.config.resolv_conf_path),
        )

    async def _verify_egress(self, timeout: float | None = None) -> bool:
        if not self.config.public_egress:
            return True
        budget = timeout if timeout is not None else self.config.probe_timeout_secs
        if budget <= 0:
            return False
        return await asyncio.to_thread(
            verify_egress,
            self.config.docker_bin,
            self.config.nft_bin,
            budget,
            self.config.host_public_ips,
            str(self.config.resolv_conf_path),
        )

    async def _destroy(self, name: str, timeout: float) -> bool:
        return await asyncio.to_thread(
            destroy_container, self.config.docker_bin, name, timeout
        )

    async def sweep_orphans(self, timeout: float | None = None) -> bool:
        """Destroys labeled containers from a previous supervisor or failed cleanup.

        Running jobs are skipped because their own watchdog owns them. Returns
        False when a container could not be destroyed or the list failed.
        """
        budget = timeout if timeout is not None else self.config.probe_timeout_secs
        deadline = time.monotonic() + budget
        listed = await asyncio.to_thread(
            list_containers, self.config.docker_bin, min(budget, 2.0)
        )
        if listed is None:
            with self.state_lock:
                self.healthy = False
            return False
        with self.state_lock:
            active = set(self.active)
        swept = 0
        for name in listed:
            if name in active:
                continue
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                with self.state_lock:
                    self.orphans.add(name)
                    self.healthy = False
                return False
            confirmed = await self._destroy(name, remaining)
            with self.state_lock:
                if confirmed:
                    if name in self.slot_orphans:
                        self.slot_orphans.discard(name)
                        self.busy = max(0, self.busy - 1)
                    self.orphans.discard(name)
                    self.active.discard(name)
                else:
                    self.orphans.add(name)
                    self.healthy = False
                    return False
            swept += 1
        if swept:
            log(f"swept {swept} stale container(s)")
        return True

    async def recover(self, timeout: float | None = None) -> bool:
        """Guard, sweep stale containers and probe within one shared deadline."""
        budget = timeout if timeout is not None else self.config.probe_timeout_secs
        deadline = time.monotonic() + budget
        with self.state_lock:
            observed_generation = self.recovery_generation
        if not await self._acquire_lock(self.recovery_lock, deadline):
            with self.state_lock:
                if self.recovery_generation != observed_generation:
                    return self.healthy
                if self.recovery_lock.locked():
                    return False
                self.healthy = False
                self.last_probe = time.monotonic()
            return False
        ran = False
        try:
            with self.state_lock:
                if self.recovery_generation != observed_generation:
                    return self.healthy
            ran = True
            guard_ok = True
            if self.config.public_egress:
                guard_ok = await self._bounded(
                    self._guard_deadline(deadline), self._ensure_egress
                )
            with self.state_lock:
                orphans = list(self.orphans)
            for name in orphans:
                if await self._bounded(
                    deadline,
                    lambda remaining, name=name: self._destroy(name, remaining),
                ):
                    with self.state_lock:
                        if name in self.orphans:
                            self.orphans.discard(name)
                            if name in self.slot_orphans:
                                self.slot_orphans.discard(name)
                                self.busy = max(0, self.busy - 1)
                            self.active.discard(name)
            sweep_ok = await self._bounded(
                deadline,
                lambda timeout: self.sweep_orphans(timeout=timeout),
            )
            probe_ok = False
            if guard_ok and sweep_ok:
                probe_ok = await self._bounded(
                    deadline, self._probe_runtime
                )
            with self.state_lock:
                self.healthy = (
                    guard_ok and sweep_ok and probe_ok and not self.orphans
                )
                self.last_probe = time.monotonic()
                return self.healthy
        finally:
            if ran:
                with self.state_lock:
                    self.recovery_generation += 1
            self.recovery_lock.release()

    async def _reaper_loop(self) -> None:
        try:
            while True:
                await asyncio.sleep(self.config.reaper_interval_secs)
                try:
                    policy_ok = await self._verify_egress()
                    if not policy_ok:
                        with self.state_lock:
                            self.healthy = False
                        await self.recover(
                            timeout=self.config.probe_timeout_secs
                        )
                        continue
                    swept = await self.sweep_orphans(
                        timeout=self.config.probe_timeout_secs
                    )
                    with self.state_lock:
                        needs_recovery = bool(self.orphans) or not self.healthy
                    if needs_recovery or not swept:
                        await self.recover(timeout=self.config.probe_timeout_secs)
                except Exception as error:
                    log(f"reaper error: {type(error).__name__}")
        except asyncio.CancelledError:
            return

    # ---- execution ------------------------------------------------------

    def _job_sync(
        self, request_id: str, code: str, name: str, public_egress: bool, deadline: float
    ) -> tuple[dict[str, Any], bool, bool]:
        """Runs one container and returns (response, cleanup_confirmed, started)."""
        wall = self.config.wall_deadline_secs
        cleanup_budget = min(1.5, max(0.5, wall * 0.2))
        exec_deadline = deadline - cleanup_budget
        if exec_deadline <= time.monotonic():
            return response_frame(request_id, "timeout"), False, False
        started = False
        proc: subprocess.Popen[bytes] | None = None
        capture = Capture(cap=self.config.max_output_bytes)
        reader_done = [threading.Event(), threading.Event()]
        reader_stop = threading.Event()
        readers: list[tuple[threading.Thread, Any]] = []
        writer: threading.Thread | None = None
        exit_event = threading.Event()
        try:
            try:
                proc = subprocess.Popen(
                    [
                        self.config.docker_bin,
                        "run",
                        "--name",
                        name,
                        *CONTAINER_FLAGS,
                        *container_network_flags(
                            public_egress,
                            str(self.config.resolv_conf_path),
                        ),
                        "-i",
                        self.config.image,
                        *PYTHON_COMMAND,
                    ],
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                    bufsize=0,
                )
            except (OSError, ValueError):
                with self.state_lock:
                    self.healthy = False
                return response_frame(request_id, "startup_failed"), False, False
            if proc.stdin is None or proc.stdout is None or proc.stderr is None:
                proc.kill()
                with self.state_lock:
                    self.healthy = False
                return response_frame(request_id, "startup_failed"), False, False
            started = True
            for index, (stream, sink) in enumerate(
                ((proc.stdout, capture.buffer_out), (proc.stderr, capture.buffer_err))
            ):
                def reader(stream: Any = stream, sink: bytearray = sink, index: int = index) -> None:
                    read_bounded_pipe(
                        stream, capture, sink, reader_done[index], reader_stop
                    )

                thread = threading.Thread(target=reader, daemon=True)
                thread.start()
                readers.append((thread, stream))
            code_bytes = code.encode("utf-8")

            def feed() -> None:
                try:
                    proc.stdin.write(code_bytes)
                    proc.stdin.close()
                except (BrokenPipeError, OSError, ValueError):
                    pass

            writer = threading.Thread(target=feed, daemon=True)
            writer.start()

            def wait_exit() -> None:
                try:
                    proc.wait()
                finally:
                    exit_event.set()

            threading.Thread(target=wait_exit, daemon=True).start()

            timed_out = False
            while True:
                if exit_event.wait(0.01):
                    break
                if capture.limit_hit:
                    break
                if time.monotonic() >= exec_deadline:
                    timed_out = True
                    break
            cleanup_confirmed: bool | None = None
            state_status: str | None = None
            state: dict[str, Any] | None = None
            if timed_out or capture.limit_hit:
                inspect_budget = min(
                    0.5, max(0.05, (deadline - time.monotonic()) - 0.1)
                )
                state_status, state = inspect_container_state(
                    self.config.docker_bin, name, inspect_budget
                )
                cleanup_confirmed = self._destroy_sync(
                    name, max(0.1, deadline - time.monotonic())
                )
                exit_event.wait(max(0.0, min(0.2, deadline - time.monotonic())))
                if proc.poll() is None:
                    proc.kill()
                    try:
                        proc.wait(timeout=0.2)
                    except subprocess.TimeoutExpired:
                        pass
            else:
                drain_deadline = min(exec_deadline, time.monotonic() + 0.5)
                for event in reader_done:
                    event.wait(max(0.0, drain_deadline - time.monotonic()))
                inspect_budget = min(
                    0.5, max(0.1, (deadline - time.monotonic()) - 0.2)
                )
                state_status, state = inspect_container_state(
                    self.config.docker_bin, name, inspect_budget
                )
                cleanup_confirmed = self._destroy_sync(
                    name, max(deadline - time.monotonic(), 0.1)
                )
            out_bytes, err_bytes, limit_hit = capture.snapshot()
            stdout_text, cut_out = decode_bounded(out_bytes, self.config.max_output_bytes)
            remaining_out = max(
                0, self.config.max_output_bytes - len(stdout_text.encode("utf-8"))
            )
            stderr_text, cut_err = decode_bounded(err_bytes, remaining_out)
            truncated = limit_hit or cut_out or cut_err
            if not cleanup_confirmed:
                with self.state_lock:
                    self.healthy = False
                return response_frame(request_id, "unhealthy"), False, started
            if state_status != "ok" or state is None:
                with self.state_lock:
                    self.healthy = False
                return response_frame(request_id, "startup_failed"), True, started
            runtime_error = state.get("Error")
            status = state.get("Status")
            started_at = state.get("StartedAt")
            oom_killed = state.get("OOMKilled") is True
            exit_code: int | None = None
            if timed_out or limit_hit:
                allowed_status = status in ("running", "exited")
                valid_exit = True
            else:
                allowed_status = status == "exited"
                state_exit = state.get("ExitCode")
                if isinstance(state_exit, int) and not isinstance(state_exit, bool):
                    exit_code = state_exit
                valid_exit = exit_code is not None
            not_started = (
                (isinstance(runtime_error, str) and bool(runtime_error.strip()))
                or not allowed_status
                or not isinstance(started_at, str)
                or not started_at.strip()
                or started_at.startswith("0001-01-01")
                or not valid_exit
            )
            if not_started:
                with self.state_lock:
                    self.healthy = False
                return response_frame(request_id, "startup_failed"), True, started
            if timed_out:
                category = "timeout"
            elif limit_hit:
                category = "output_limit"
            elif oom_killed:
                category = "memory_limit"
            elif exit_code == 0:
                category = "ok"
            else:
                category = "nonzero_exit"
            artifact_wire = capture.artifact_bytes() if category == "ok" else None
            artifacts = parse_artifacts(artifact_wire) if artifact_wire else []
            return (
                response_frame(
                    request_id,
                    category,
                    exit_code if category in ("ok", "nonzero_exit") else None,
                    stdout_text,
                    stderr_text,
                    truncated,
                    artifacts,
                ),
                True,
                started,
            )
        finally:
            if proc is not None and proc.poll() is None:
                proc.kill()
            reader_stop.set()
            for thread, _stream in readers:
                thread.join(timeout=0.2)
            if writer is not None:
                writer.join(timeout=0.2)
            if proc is not None:
                in_use: set[int] = set()
                if proc.stdin is not None and writer is not None and writer.is_alive():
                    in_use.add(id(proc.stdin))
                for thread, stream in readers:
                    if stream is not None and thread.is_alive():
                        in_use.add(id(stream))
                for stream in (proc.stdin, proc.stdout, proc.stderr):
                    if stream is not None and id(stream) not in in_use:
                        try:
                            stream.close()
                        except OSError:
                            pass

    def _destroy_sync(self, name: str, timeout: float) -> bool:
        return destroy_container(self.config.docker_bin, name, timeout)

    async def execute(self, request: dict[str, Any]) -> dict[str, Any]:
        request_id = str(request["request_id"])
        code = str(request["code"])
        public_egress = request.get("public_egress", False) is True
        deadline = time.monotonic() + self.config.wall_deadline_secs
        if public_egress and not self.config.public_egress:
            with self.state_lock:
                self.healthy = False
            return response_frame(request_id, "unhealthy")

        if not await self._acquire_lock(self.slot_lock, deadline):
            return response_frame(request_id, "unhealthy")
        try:
            with self.state_lock:
                if self.busy >= self.config.max_slots:
                    return response_frame(request_id, "rate_limited")
                healthy = self.healthy
                need_recover = (
                    not healthy
                    and time.monotonic() - self.last_probe
                    >= self.config.recovery_interval_secs
                )
        finally:
            self.slot_lock.release()

        if not healthy:
            if not need_recover:
                return response_frame(request_id, "unhealthy")
            if not await self.recover(timeout=self._remaining(deadline)):
                return response_frame(request_id, "unhealthy")
            if not await self._acquire_lock(self.slot_lock, deadline):
                return response_frame(request_id, "unhealthy")
            try:
                with self.state_lock:
                    if not self.healthy:
                        return response_frame(request_id, "unhealthy")
                    if self.busy >= self.config.max_slots:
                        return response_frame(request_id, "rate_limited")
            finally:
                self.slot_lock.release()

        if public_egress:
            if not await self._bounded(deadline, self._verify_egress):
                with self.state_lock:
                    self.healthy = False
                return response_frame(request_id, "unhealthy")

        if not await self._acquire_lock(self.slot_lock, deadline):
            return response_frame(request_id, "unhealthy")
        try:
            with self.state_lock:
                if not self.healthy:
                    return response_frame(request_id, "unhealthy")
                if self.busy >= self.config.max_slots:
                    return response_frame(request_id, "rate_limited")
                self.busy += 1
                name = f"maksut-python-{uuid.uuid4().hex[:24]}"
                self.active.add(name)
        finally:
            self.slot_lock.release()

        response: dict[str, Any] = response_frame(request_id, "unhealthy")
        confirmed = False
        started = True
        try:
            response, confirmed, started = await asyncio.to_thread(
                self._job_sync, request_id, code, name, public_egress, deadline
            )
        except Exception as error:  # never leak internals or keep a slot hostage
            log(f"job error: {type(error).__name__}")
            with self.state_lock:
                self.healthy = False
            response = response_frame(request_id, "unhealthy")
            confirmed = False
            started = True
        finally:
            with self.state_lock:
                self.active.discard(name)
                if confirmed or not started:
                    self.busy = max(0, self.busy - 1)
                else:
                    self.orphans.add(name)
                    self.slot_orphans.add(name)
                    self.healthy = False
        return response

    # ---- protocol ---------------------------------------------------------

    async def handle_connection(
        self, reader: asyncio.StreamReader, writer: asyncio.StreamWriter
    ) -> None:
        if self.connections >= MAX_CONNECTIONS:
            writer.close()
            return
        self.connections += 1
        try:
            try:
                line = await asyncio.wait_for(
                    reader.readuntil(b"\n"), timeout=REQUEST_READ_TIMEOUT_SECS
                )
            except (asyncio.TimeoutError, asyncio.LimitOverrunError, asyncio.IncompleteReadError):
                writer.close()
                return
            if len(line) > MAX_REQUEST_LINE_BYTES:
                writer.close()
                return
            try:
                value = json.loads(line.decode("utf-8"))
            except (UnicodeDecodeError, ValueError):
                writer.close()
                return
            request = validate_request(value, self.config.max_code_bytes)
            if request is None:
                writer.close()
                return
            response = await self.execute(request)
            payload = (json.dumps(response, ensure_ascii=False) + "\n").encode("utf-8")
            writer.write(payload)
            await asyncio.wait_for(writer.drain(), timeout=RESPONSE_WRITE_TIMEOUT_SECS)
        except (ConnectionError, BrokenPipeError, asyncio.TimeoutError):
            pass
        finally:
            self.connections = max(0, self.connections - 1)
            writer.close()
            try:
                await writer.wait_closed()
            except (ConnectionError, BrokenPipeError):
                pass

    async def start(self) -> None:
        path = self.config.socket_path
        path.parent.mkdir(parents=True, exist_ok=True)
        try:
            path.unlink()
        except FileNotFoundError:
            pass
        deadline = time.monotonic() + self.config.probe_timeout_secs
        guard_ok = True
        if self.config.public_egress:
            guard_ok = await self._bounded(
                self._guard_deadline(deadline), self._ensure_egress
            )
        swept = await self._bounded(
            deadline,
            lambda timeout: self.sweep_orphans(timeout=timeout),
        )
        probed = False
        if guard_ok and swept:
            probed = await self._bounded(deadline, self._probe_runtime)
        with self.state_lock:
            self.healthy = guard_ok and swept and probed and not self.orphans
            self.last_probe = time.monotonic()
        self.server = await asyncio.start_unix_server(
            self.handle_connection,
            path=str(path),
            limit=MAX_REQUEST_LINE_BYTES + 2,
        )
        os.chmod(path, self.config.socket_mode)
        self._reaper_task = asyncio.create_task(self._reaper_loop())
        log(f"listening on {path} healthy={self.healthy} image={self.config.image}")

    async def close(self) -> None:
        if self._reaper_task is not None:
            self._reaper_task.cancel()
            try:
                await self._reaper_task
            except asyncio.CancelledError:
                pass
            self._reaper_task = None
        if self.server is not None:
            self.server.close()
            await self.server.wait_closed()
        with self.state_lock:
            names = list(self.active) + list(self.orphans)
        for name in names:
            await self._destroy(name, min(1.0, self.config.wall_deadline_secs))


async def main_async(config: Config) -> None:
    supervisor = Supervisor(config)
    await supervisor.start()
    stop = asyncio.Event()
    loop = asyncio.get_running_loop()
    for sig in (signal.SIGINT, signal.SIGTERM):
        try:
            loop.add_signal_handler(sig, stop.set)
        except (NotImplementedError, RuntimeError):
            pass
    try:
        await stop.wait()
    finally:
        await supervisor.close()


def main(argv: list[str] | None = None) -> int:
    try:
        config = Config.from_args(argv)
    except ValueError as error:
        log(f"invalid configuration: {error}")
        return 2
    asyncio.run(main_async(config))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
