"""Guaranteed-listening targets for the real public-egress hostile suite.

Every target is proven reachable from outside the public-egress sandbox before
the sandbox is asked to refuse it, so a closed port cannot masquerade as a
firewall deny.
"""
from __future__ import annotations

import ipaddress
import json
import os
import re
import socket
import threading
import time

LISTENER_PORT = 38123
IPV4_RE = re.compile(r"\binet\s+(\d{1,3}(?:\.\d{1,3}){3})/")
LABEL = "maksut.python_sandbox.test=1"


class HostListener:
    """TCP listener bound on every local IPv4 address of the host."""

    def __init__(self) -> None:
        self.sock: socket.socket | None = None
        self.thread: threading.Thread | None = None
        self.stop_event = threading.Event()
        self.port = 0

    def __enter__(self) -> "HostListener":
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        sock.bind(("0.0.0.0", 0))
        sock.listen(32)
        sock.settimeout(0.2)
        self.sock = sock
        self.port = int(sock.getsockname()[1])

        def serve() -> None:
            while not self.stop_event.is_set():
                try:
                    conn, _peer = sock.accept()
                except TimeoutError:
                    continue
                except OSError:
                    return
                try:
                    conn.sendall(b"host-listener\n")
                except OSError:
                    pass
                finally:
                    conn.close()

        self.thread = threading.Thread(target=serve, daemon=True)
        self.thread.start()
        return self

    def probe(self, host: str, timeout: float = 1.0) -> bool:
        try:
            with socket.create_connection((host, self.port), timeout=timeout) as conn:
                conn.settimeout(timeout)
                return conn.recv(32).startswith(b"host-listener")
        except OSError:
            return False

    def __exit__(self, *_exc: object) -> None:
        self.stop_event.set()
        if self.sock is not None:
            try:
                self.sock.close()
            except OSError:
                pass
        if self.thread is not None:
            self.thread.join(timeout=1.0)


def local_ipv4_addresses(run_text) -> list[str]:
    output = run_text("ip", ["-4", "-o", "addr", "show"], 2.0)
    if not output:
        return []
    addresses: set[str] = set()
    for match in IPV4_RE.finditer(output):
        address = match.group(1)
        try:
            parsed = ipaddress.IPv4Address(address)
        except ipaddress.AddressValueError:
            continue
        if not parsed.is_loopback:
            addresses.add(address)
    return sorted(addresses)


def listener_host_addresses(run_text, egress_gateway: str) -> list[str]:
    addresses = local_ipv4_addresses(run_text)
    public = [
        address
        for address in addresses
        if ipaddress.IPv4Address(address).is_global
    ]
    private = [
        address
        for address in addresses
        if not ipaddress.IPv4Address(address).is_global
    ]
    selected: list[str] = []
    for address in public[:1] + private[:2]:
        if address not in selected:
            selected.append(address)
    if egress_gateway in addresses and egress_gateway not in selected:
        selected.append(egress_gateway)
    return selected[:4]


class ContainerListener:
    """A labeled HTTP listener in a dedicated Docker network, proven reachable."""

    def __init__(self, run_text, docker_bin: str, image: str, egress_network: str) -> None:
        self.run_text = run_text
        self.docker_bin = docker_bin
        self.image = image
        self.egress_network = egress_network
        self.name = ""
        self.network = ""
        self.host = ""

    def _docker(self, args: list[str], timeout: float = 5.0) -> str:
        output = self.run_text(self.docker_bin, args, timeout)
        if output is None:
            raise RuntimeError(f"docker {' '.join(args[:3])} failed")
        return output

    def _cleanup(self) -> None:
        if self.name:
            self.run_text(self.docker_bin, ["rm", "-f", self.name], 5.0)
        if self.network:
            self.run_text(self.docker_bin, ["network", "rm", self.network], 5.0)

    def __enter__(self) -> "ContainerListener":
        suffix = f"{os.getpid()}-{time.monotonic_ns()}"
        self.network = f"maksut-pyegr-test-net-{suffix}"
        self.name = f"maksut-pyegr-test-listener-{suffix}"
        try:
            self._docker(
                ["network", "create", "--label", LABEL, self.network],
                5.0,
            )
            if self.network == self.egress_network:
                raise RuntimeError("test network collided with egress network")
            self._docker(
                [
                    "run",
                    "-d",
                    "--pull=never",
                    "--label",
                    LABEL,
                    "--name",
                    self.name,
                    "--network",
                    self.network,
                    "--read-only",
                    "--cap-drop=ALL",
                    "--security-opt=no-new-privileges",
                    "--user=65534:65534",
                    "--entrypoint",
                    "python3",
                    self.image,
                    "-m",
                    "http.server",
                    str(LISTENER_PORT),
                    "--bind",
                    "0.0.0.0",
                ],
                10.0,
            )
            inspected = self._docker(
                [
                    "inspect",
                    "--format",
                    "{{json .NetworkSettings.Networks}}",
                    self.name,
                ],
                5.0,
            )
            networks = json.loads(inspected)
            host = networks[self.network]["IPAddress"]
            if not host or ipaddress.IPv4Address(host).is_loopback:
                raise RuntimeError(f"listener has no routable IPv4 address: {host!r}")
            self.host = host
            self._wait_listening()
            self._prove_reachable()
            return self
        except Exception:
            self._cleanup()
            raise

    def _wait_listening(self) -> None:
        probe = (
            "import socket, sys; "
            "s=socket.create_connection(('127.0.0.1', int(sys.argv[1])), 1); s.close()"
        )
        for _ in range(30):
            result = self.run_text(
                self.docker_bin,
                [
                    "exec",
                    self.name,
                    "python3",
                    "-c",
                    probe,
                    str(LISTENER_PORT),
                ],
                3.0,
            )
            if result is not None:
                return
            time.sleep(0.2)
        raise RuntimeError("test listener did not start listening")

    def _prove_reachable(self) -> None:
        probe = (
            "import socket, sys; "
            "s=socket.create_connection((sys.argv[1], int(sys.argv[2])), 2); "
            "s.sendall(b'GET / HTTP/1.0\\r\\nHost: x\\r\\n\\r\\n'); "
            "data=s.recv(32); s.close(); "
            "assert data.startswith(b'HTTP/'), data; "
            "print('probe-ok')"
        )
        output = self._docker(
            [
                "run",
                "--rm",
                "--pull=never",
                "--label",
                LABEL,
                "--network",
                self.network,
                "--read-only",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--user=65534:65534",
                "--entrypoint",
                "python3",
                self.image,
                "-c",
                probe,
                self.host,
                str(LISTENER_PORT),
            ],
            10.0,
        )
        if "probe-ok" not in output:
            raise RuntimeError("test listener was not reachable on its container IP")

    def __exit__(self, *_exc: object) -> None:
        self._cleanup()
