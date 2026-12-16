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

ENABLED = os.environ.get("MAKSUT_SANDBOX_RUNSC") == "1"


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


if __name__ == "__main__":
    unittest.main()
