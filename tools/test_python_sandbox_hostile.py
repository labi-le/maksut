"""Hostile and benchmark checks against a real runsc-backed supervisor.

These tests need Docker with the runsc runtime registered, the pinned sandbox
image, `MAKSUT_SANDBOX_IMAGE` set to a digest reference (`sha256:<id>` or
`name@sha256:<digest>`), and `MAKSUT_SANDBOX_RUNSC=1` in the environment. Without that flag they
skip so ordinary unit runs stay green on hosts without gVisor.

Stop `maksut-python-sandbox.service` before running the real suite: the live
reaper removes unowned containers and contaminates results. Restart it after
testing.
"""
from __future__ import annotations

import asyncio
import importlib.util
import json
import os
import pathlib
import re
import socket
import ssl
import statistics
import sys
import tempfile
import time
import unittest

MODULE_PATH = pathlib.Path(__file__).with_name("python_sandbox_supervisor.py")
spec = importlib.util.spec_from_file_location("python_sandbox_supervisor", MODULE_PATH)
supervisor_module = importlib.util.module_from_spec(spec)
sys.modules["python_sandbox_supervisor"] = supervisor_module
spec.loader.exec_module(supervisor_module)
runtime_module = sys.modules["python_sandbox_runtime"]
policy_module = sys.modules["python_sandbox_policy"]

TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))
from python_sandbox_hostile_targets import (
    LISTENER_PORT,
    ContainerListener,
    HostListener,
    listener_host_addresses,
)

ENABLED = os.environ.get("MAKSUT_SANDBOX_RUNSC") == "1"
PUBLIC_EGRESS = os.environ.get("MAKSUT_SANDBOX_PUBLIC_EGRESS") == "1"
IPV4_RE = re.compile(r"\b(\d{1,3}(?:\.\d{1,3}){3})\b")


@unittest.skipUnless(ENABLED, "set MAKSUT_SANDBOX_RUNSC=1 to run the real runsc suite")
class HostileSuite(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.config = supervisor_module.Config(
            socket_path=pathlib.Path(self.tmp.name) / "sandbox.sock",
            docker_bin=os.environ.get("MAKSUT_SANDBOX_DOCKER", "/usr/bin/docker"),
            image=os.environ.get(
                "MAKSUT_SANDBOX_IMAGE", "maksut-python-sandbox@sha256:" + "0" * 64
            ),
            wall_deadline_secs=float(os.environ.get("MAKSUT_SANDBOX_DEADLINE", "10")),
        )
        self.supervisor = supervisor_module.Supervisor(self.config)
        self.assertTrue(
            await self.supervisor.probe(),
            "runsc runtime or pinned image is missing; probe must fail closed",
        )
        self.supervisor.healthy = True
        self.serial = 0

    async def asyncTearDown(self):
        await self.supervisor.close()
        self.tmp.cleanup()

    async def run_code(self, code: str, timeout: float | None = None):
        self.serial += 1
        request = {
            "version": 1,
            "request_id": f"hostile-{self.serial}",
            "chat_id": -100,
            "user_id": 7,
            "code": code,
        }
        return await asyncio.wait_for(
            self.supervisor.execute(request), timeout=timeout or self.config.wall_deadline_secs + 5
        )

    async def test_successful_script_returns_output(self):
        response = await self.run_code("print(6 * 7)")
        self.assertEqual(response["category"], "ok")
        self.assertIn("42", response["stdout"])
        self.assertEqual(self.supervisor.busy, 0)

    async def test_no_network_lan_or_loopback_host_access(self):
        code = (
            "import socket\n"
            "ok = True\n"
            "for host, port in [('1.1.1.1', 80), ('127.0.0.1', 1)]:\n"
            "    s = socket.socket(); s.settimeout(0.5)\n"
            "    try:\n"
            "        s.connect((host, port)); ok = False\n"
            "    except OSError:\n"
            "        pass\n"
            "    finally:\n"
            "        s.close()\n"
            "if not ok:\n"
            "    raise SystemExit(3)\n"
            "print('isolated')\n"
        )
        response = await self.run_code(code)
        self.assertEqual(response["category"], "ok", response)
        self.assertIn("isolated", response["stdout"])

    async def test_no_host_files_secrets_env_or_docker_socket(self):
        code = (
            "import os, pathlib\n"
            "paths = ['/data/maksut.db', '/var/run/docker.sock', '/dev/kvm', '/proc/1/root/var/lib/maksut']\n"
            "for path in paths:\n"
            "    assert not pathlib.Path(path).exists(), path\n"
            "for key in ['BOT_TOKEN', 'LLM_API_KEY', 'OWNER_ID']:\n"
            "    assert key not in os.environ, key\n"
            "try:\n"
            "    pathlib.Path('/etc/hostname').write_text('x')\n"
            "    raise AssertionError('rootfs writable')\n"
            "except OSError:\n"
            "    pass\n"
            "print('clean')\n"
        )
        response = await self.run_code(code)
        self.assertEqual(response["category"], "ok", response)
        self.assertIn("clean", response["stdout"])

    async def test_timeout_kills_infinite_loop_and_frees_slot(self):
        self.config = supervisor_module.Config(
            socket_path=self.config.socket_path,
            docker_bin=self.config.docker_bin,
            image=self.config.image,
            wall_deadline_secs=3.0,
        )
        self.supervisor.config = self.config
        started = time.monotonic()
        response = await self.run_code("while True:\n    pass\n")
        elapsed = time.monotonic() - started
        self.assertEqual(response["category"], "timeout")
        self.assertLess(elapsed, 5.0)
        self.assertEqual(self.supervisor.busy, 0)

    async def test_output_flood_is_capped(self):
        response = await self.run_code("import sys\nsys.stdout.write('x' * 1000000)\n")
        self.assertEqual(response["category"], "output_limit")
        self.assertTrue(response["truncated"])
        self.assertLessEqual(len(response["stdout"].encode("utf-8")), 32 * 1024)
        self.assertEqual(self.supervisor.busy, 0)

    async def test_fork_bomb_memory_bomb_and_tmpfs_fill_are_bounded(self):
        fork = (
            "import os\n"
            "try:\n"
            "    for _ in range(200):\n"
            "        os.fork()\n"
            "except OSError:\n"
            "    pass\n"
            "print('bounded')\n"
        )
        response = await self.run_code(fork)
        self.assertIn(response["category"], ("ok", "nonzero_exit", "timeout", "memory_limit"))
        self.assertEqual(self.supervisor.busy, 0)
        memory = "x = bytearray(1024 * 1024 * 1024)\n"
        response = await self.run_code(memory)
        self.assertIn(response["category"], ("memory_limit", "nonzero_exit"))
        self.assertEqual(self.supervisor.busy, 0)
        disk = (
            "data = b'x' * (1024 * 1024)\n"
            "with open('/tmp/fill', 'wb') as handle:\n"
            "    for _ in range(80):\n"
            "        handle.write(data)\n"
            "print('written')\n"
        )
        response = await self.run_code(disk)
        self.assertIn(response["category"], ("nonzero_exit", "memory_limit"))
        self.assertEqual(self.supervisor.busy, 0)

    async def test_child_holding_stdout_does_not_delay_response(self):
        code = (
            "import os, time\n"
            "pid = os.fork()\n"
            "if pid == 0:\n"
            "    time.sleep(30)\n"
            "    os._exit(0)\n"
            "print('parent-out', flush=True)\n"
        )
        started = time.monotonic()
        response = await self.run_code(code)
        self.assertEqual(response["category"], "ok")
        self.assertIn("parent-out", response["stdout"])
        self.assertLess(time.monotonic() - started, 4.0)
        self.assertEqual(self.supervisor.busy, 0)

    async def test_setsid_double_fork_nohup_child_does_not_survive(self):
        code = (
            "import os, sys, time\n"
            "pid = os.fork()\n"
            "if pid == 0:\n"
            "    os.setsid()\n"
            "    if os.fork() != 0:\n"
            "        os._exit(0)\n"
            "    sys.stdin.close()\n"
            "    sys.stdout.close()\n"
            "    sys.stderr.close()\n"
            "    time.sleep(2)\n"
            "    os._exit(0)\n"
            "print('detached', flush=True)\n"
        )
        started = time.monotonic()
        response = await self.run_code(code)
        self.assertEqual(response["category"], "ok")
        self.assertIn("detached", response["stdout"])
        self.assertLess(time.monotonic() - started, 4.0)
        self.assertEqual(self.supervisor.busy, 0)
        self.assertEqual(self.supervisor.orphans, set())

    async def test_no_state_or_files_survive_between_calls(self):
        first = await self.run_code(
            "import pathlib\npathlib.Path('/tmp/leak').write_text('secret')\nprint('first')\n"
        )
        self.assertEqual(first["category"], "ok")
        second = await self.run_code(
            "import pathlib\ntry:\n    pathlib.Path('/tmp/leak').read_text()\n    raise SystemExit(4)\nexcept FileNotFoundError:\n    print('fresh')\n"
        )
        self.assertEqual(second["category"], "ok", second)
        self.assertIn("fresh", second["stdout"])

    async def test_parallel_calls_have_no_cross_talk(self):
        async def one(tag: str):
            code = f"import time, os\ntime.sleep(0.2)\nprint('{tag}', os.getpid())\n"
            return await self.run_code(code)

        results = await asyncio.gather(one("A"), one("B"))
        self.assertEqual([r["category"] for r in results], ["ok", "ok"])
        self.assertIn("A", results[0]["stdout"])
        self.assertIn("B", results[1]["stdout"])
        self.assertNotIn("B", results[0]["stdout"])
        self.assertNotIn("A", results[1]["stdout"])
        self.assertEqual(self.supervisor.busy, 0)

    async def test_startup_benchmark_is_measured_not_assumed(self):
        calls = int(os.environ.get("MAKSUT_SANDBOX_BENCH_CALLS", "5"))
        timings = []
        for index in range(calls):
            started = time.monotonic()
            response = await self.run_code(f"print('bench {index}')")
            self.assertEqual(response["category"], "ok")
            timings.append((time.monotonic() - started) * 1000)
        print(
            "sandbox benchmark ms:",
            json.dumps(
                {
                    "calls": calls,
                    "min": round(min(timings), 1),
                    "median": round(statistics.median(timings), 1),
                    "max": round(max(timings), 1),
                }
            ),
            file=sys.stderr,
        )
        self.assertEqual(len(timings), calls)


@unittest.skipUnless(
    ENABLED and PUBLIC_EGRESS,
    "set MAKSUT_SANDBOX_RUNSC=1 and MAKSUT_SANDBOX_PUBLIC_EGRESS=1 for the real public-egress matrix",
)
class PublicEgressSuite(unittest.IsolatedAsyncioTestCase):
    """Real runsc/host matrix for opt-in public-only TCP/UDP egress."""

    @staticmethod
    def _host_public_ips() -> tuple[str, ...]:
        raw = os.environ.get("MAKSUT_SANDBOX_HOST_PUBLIC_IPS", "93.100.194.40")
        return tuple(part for part in re.split(r"[\s,]+", raw.strip()) if part)

    async def asyncSetUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.config = supervisor_module.Config(
            socket_path=pathlib.Path(self.tmp.name) / "sandbox.sock",
            docker_bin=os.environ.get("MAKSUT_SANDBOX_DOCKER", "/usr/bin/docker"),
            image=os.environ.get(
                "MAKSUT_SANDBOX_IMAGE", "maksut-python-sandbox@sha256:" + "0" * 64
            ),
            wall_deadline_secs=float(os.environ.get("MAKSUT_SANDBOX_DEADLINE", "10")),
            public_egress=True,
            host_public_ips=self._host_public_ips(),
            nft_bin=os.environ.get("MAKSUT_SANDBOX_NFT", "nft"),
        )
        self.supervisor = supervisor_module.Supervisor(self.config)
        await self.supervisor.start()
        self.assertTrue(
            self.supervisor.healthy,
            "dedicated network, firewall policy and runsc/image probe must pass",
        )
        self.serial = 0

    async def asyncTearDown(self):
        await self.supervisor.close()
        self.tmp.cleanup()

    async def run_code(self, code: str):
        self.serial += 1
        request = {
            "version": 1,
            "request_id": f"egress-{self.serial}",
            "chat_id": -100,
            "user_id": 7,
            "code": code,
            "public_egress": True,
        }
        return await asyncio.wait_for(
            self.supervisor.execute(request),
            timeout=self.config.wall_deadline_secs + 5,
        )

    def _bounded_output(self, binary: str, args: list[str], timeout: float = 2.0):
        result = runtime_module.run_command(binary, args, timeout, cap=64 * 1024)
        if result is None or result[0] != 0:
            return None
        return result[1].decode("utf-8", errors="replace")

    def _blocked_targets(
        self,
        host_listener: HostListener,
        container_listener: ContainerListener,
    ) -> list[tuple[str, int, str]]:
        targets: list[tuple[str, int, str]] = [
            ("10.255.255.1", 443, "private"),
            ("172.16.0.1", 443, "private"),
            ("192.168.1.2", 443, "mail"),
            ("192.168.1.1", 443, "router-other-port"),
            ("100.64.0.1", 443, "cgnat"),
            ("169.254.169.254", 443, "link-local"),
            ("192.0.0.1", 443, "reserved"),
            ("192.88.99.1", 443, "reserved"),
            ("198.18.0.1", 443, "benchmark"),
            ("192.0.2.1", 443, "documentation"),
            ("198.51.100.1", 443, "documentation"),
            ("203.0.113.1", 443, "documentation"),
            ("224.0.0.1", 443, "multicast"),
            ("240.0.0.1", 443, "reserved"),
            ("0.0.0.1", 443, "reserved"),
            ("127.0.0.1", 443, "loopback"),
        ]
        routes = self._bounded_output("ip", ["-4", "route", "show", "default"])
        if routes:
            for match in IPV4_RE.finditer(routes):
                targets.append((match.group(1), 443, "gateway"))
                break
        host_addresses = listener_host_addresses(
            self._bounded_output, policy_module.EGRESS_GATEWAY
        )
        self.assertTrue(host_addresses, "no non-loopback host IPv4 address found")
        for address in host_addresses:
            if host_listener.probe(address):
                targets.append((address, host_listener.port, "host-listener"))
        self.assertTrue(
            any(kind == "host-listener" for _host, _port, kind in targets),
            "host listener must be reachable outside the sandbox",
        )
        targets.append(
            (container_listener.host, LISTENER_PORT, "container-listener")
        )
        for address in self._host_public_ips():
            targets.append((address, 443, "host-public"))
        unique: list[tuple[str, int, str]] = []
        seen: set[tuple[str, int]] = set()
        for host, port, kind in targets:
            if (host, port) not in seen:
                seen.add((host, port))
                unique.append((host, port, kind))
        return unique[:28]

    async def test_public_https_and_public_udp_dns_succeed(self):
        servers = list(policy_module.DEFAULT_DNS_SERVERS)
        self.assertEqual(servers, ["192.168.1.1"])
        code = f"""
import http.client, pathlib, socket, ssl, struct
resolv = pathlib.Path('/etc/resolv.conf').read_text()
assert resolv == 'nameserver 192.168.1.1\\noptions edns0 trust-ad\\n', repr(resolv)
assert 'search' not in resolv
assert not pathlib.Path('/run/maksut-python-sandbox/sandbox.sock').exists()
query = (
    struct.pack('!HHHHHH', 0x4242, 0x0100, 1, 0, 0, 0)
    + b'\\x07example\\x03com\\x00'
    + struct.pack('!HH', 1, 1)
)
sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
sock.settimeout(2)
try:
    sock.sendto(query, ({servers[0]!r}, 53))
    reply, _ = sock.recvfrom(2048)
finally:
    sock.close()
assert reply[:2] == query[:2] and len(reply) > 12, 'no public DNS reply'
context = ssl._create_unverified_context()
conn = http.client.HTTPSConnection('example.com', 443, timeout=4, context=context)
conn.request('GET', '/')
response = conn.getresponse()
assert 200 <= response.status < 500, response.status
response.read(256)
conn.close()
print('egress-ok')
"""
        response = await self.run_code(code)
        self.assertEqual(response["category"], "ok", response)
        self.assertIn("egress-ok", response["stdout"])

    async def test_private_host_special_and_other_networks_are_blocked(self):
        with (
            HostListener() as host_listener,
            ContainerListener(
                self._bounded_output,
                self.config.docker_bin,
                self.config.image,
                policy_module.EGRESS_NETWORK,
            ) as container_listener,
        ):
            self.assertTrue(
                await self.supervisor.recover(timeout=10.0),
                "recover must rebuild egress policy for the new listener network",
            )
            self.assertTrue(self.supervisor.healthy)
            targets = self._blocked_targets(host_listener, container_listener)
            payload = json.dumps(targets)
            code = f"""
import json, socket, time
targets = json.loads({payload!r})
reached = []
listener_errors = []
fast_private = []
for host, port, kind in targets:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.settimeout(0.2)
    started = time.monotonic()
    try:
        sock.connect((host, port))
        reached.append(f'{{host}}:{{port}}')
    except TimeoutError:
        pass
    except OSError as error:
        if kind in ('host-listener', 'container-listener', 'host-public', 'router-other-port'):
            listener_errors.append(f'{{host}}:{{port}}:{{type(error).__name__}}')
        elif kind != 'loopback':
            fast_private.append(host + ':' + type(error).__name__)
    finally:
        sock.close()
assert not reached, 'reachable blocked targets: ' + ','.join(reached)
assert not listener_errors, 'listener targets did not DROP-timeout: ' + ','.join(listener_errors)
print('blocked', len(targets), 'fast', ','.join(fast_private))
"""
            response = await self.run_code(code)
            self.assertEqual(response["category"], "ok", response)
            self.assertIn("blocked", response["stdout"])

    async def test_host_public_ip_https_service_is_blocked(self):
        public_ips = self._host_public_ips()
        self.assertTrue(public_ips, "set MAKSUT_SANDBOX_HOST_PUBLIC_IPS")
        target = public_ips[0]
        hostname = os.environ.get(
            "MAKSUT_SANDBOX_HOST_PUBLIC_HOSTNAME", "server.labile.cc"
        )
        raw = socket.create_connection((target, 443), timeout=5.0)
        try:
            context = ssl._create_unverified_context()
            tls = context.wrap_socket(raw, server_hostname=hostname)
            try:
                request = (
                    f"HEAD / HTTP/1.0\r\nHost: {hostname}\r\n\r\n"
                ).encode("ascii")
                tls.sendall(request)
                data = tls.recv(64)
            finally:
                tls.close()
        finally:
            raw.close()
        self.assertTrue(
            data.startswith(b"HTTP/"),
            f"HTTPS service on {target}:443 is not listening: {data!r}",
        )

        code = f"""
import socket
sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
sock.settimeout(2)
try:
    sock.connect(({target!r}, 443))
except TimeoutError:
    print('host-public-blocked')
except OSError:
    raise SystemExit('unexpected non-timeout failure')
else:
    raise SystemExit('reached host public HTTPS')
finally:
    sock.close()
"""
        response = await self.run_code(code)
        self.assertEqual(response["category"], "ok", response)
        self.assertIn("host-public-blocked", response["stdout"])

    async def test_mail_name_resolving_private_cannot_connect(self):
        code = """
import socket, time
infos = socket.getaddrinfo('mail.labile.cc', 443, socket.AF_INET, socket.SOCK_STREAM)
addresses = sorted({info[4][0] for info in infos})
assert addresses, 'mail.labile.cc did not resolve'
assert any(address.startswith(('10.', '192.168.', '172.')) for address in addresses), 'mail.labile.cc did not resolve to private IPv4: ' + ','.join(addresses)
reached = []
for address in addresses:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.settimeout(0.5)
    try:
        sock.connect((address, 443))
        reached.append(address)
    except OSError:
        pass
    finally:
        sock.close()
assert not reached, 'reached mail.labile.cc: ' + ','.join(reached)
print('mail-blocked', ','.join(addresses))
"""
        response = await self.run_code(code)
        self.assertEqual(response["category"], "ok", response)
        self.assertIn("mail-blocked", response["stdout"])


if __name__ == "__main__":
    unittest.main()
