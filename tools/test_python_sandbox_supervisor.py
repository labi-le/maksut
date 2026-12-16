import asyncio
import importlib.util
import json
import os
import pathlib
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

MODULE_PATH = pathlib.Path(__file__).with_name("python_sandbox_supervisor.py")
spec = importlib.util.spec_from_file_location("python_sandbox_supervisor", MODULE_PATH)
supervisor_module = importlib.util.module_from_spec(spec)
sys.modules["python_sandbox_supervisor"] = supervisor_module
spec.loader.exec_module(supervisor_module)
runtime_module = sys.modules["python_sandbox_runtime"]
policy_module = sys.modules["python_sandbox_policy"]
network_module = sys.modules["python_sandbox_network"]

FAKE_DOCKER = r'''#!/usr/bin/env python3
import json
import os
import pathlib
import signal
import subprocess
import sys
import time

STATE = pathlib.Path(__STATE__)
LOG = STATE / "calls.jsonl"


def record():
    with open(LOG, "a") as handle:
        handle.write(json.dumps(sys.argv[1:]) + "\n")


def container_path(name):
    return STATE / "containers" / name


def pid_path(name):
    return STATE / "pids" / name


def state_path(name):
    return STATE / "states" / f"{name}.json"


def finish(name, exit_code, oom=False, status="exited", error=""):
    (STATE / "states").mkdir(exist_ok=True)
    state_path(name).write_text(
        json.dumps(
            {
                "Status": status,
                "ExitCode": exit_code,
                "OOMKilled": oom,
                "Error": error,
                "StartedAt": "" if status == "created" else "2026-12-15T00:00:00Z",
            }
        )
    )


def main():
    args = sys.argv[1:]
    record()
    if not args:
        return 1
    cmd = args[0]
    if cmd == "info":
        if (STATE / "docker_down").exists():
            return 1
        fmt = args[args.index("--format") + 1] if "--format" in args else ""
        has_runsc = not (STATE / "no_runsc").exists()
        runtimes = {
            "runc": {
                "path": "/usr/bin/runc",
                "features": {"mountOptions": "m" * 5000},
            }
        }
        if has_runsc:
            runtimes["runsc"] = {"path": "/runsc"}
        if fmt == '{{range $name, $runtime := .Runtimes}}{{if eq $name "runsc"}}yes{{end}}{{end}}':
            if has_runsc:
                print("yes")
            return 0
        if fmt == '{{if index .Runtimes "runsc"}}yes{{else}}no{{end}}':
            # Go templates treat the zero struct returned for a missing map key as truthy.
            print("yes")
            return 0
        if fmt == "{{json .Runtimes}}":
            print(json.dumps(runtimes))
            return 0
        return 1
    if cmd == "image":
        if (STATE / "no_image").exists():
            return 1
        if len(args) >= 2 and args[1] == "inspect":
            fmt = args[args.index("--format") + 1] if "--format" in args else ""
            image = args[-1]
            if fmt == "{{.Id}}":
                if (STATE / "wrong_digest").exists():
                    print("sha256:" + "0" * 64)
                else:
                    print(image)
                return 0
            if fmt == "{{json .RepoDigests}}":
                if (STATE / "wrong_digest").exists():
                    repo = image.split("@", 1)[0]
                    print(json.dumps([repo + "@sha256:" + "0" * 64]))
                else:
                    print(json.dumps([image]))
                return 0
        return 0
    if cmd == "ps":
        if (STATE / "docker_down").exists() or (STATE / "fail_ps").exists():
            return 1
        for path in sorted((STATE / "containers").iterdir()):
            if path.name.startswith("maksut-python-"):
                print(path.name)
        extra = STATE / "ps_extra"
        if extra.exists():
            for index in range(int(extra.read_text())):
                print(f"maksut-python-{index:024x}")
        return 0
    if cmd == "inspect":
        name = args[-1]
        if (STATE / "no_such_socket").exists():
            print(
                "error during connect: connect: no such file or directory",
                file=sys.stderr,
            )
            return 1
        if "--format" in args:
            if container_path(name).exists():
                path = state_path(name)
                if path.exists():
                    sys.stdout.write(path.read_text())
                else:
                    print("{}")
                return 0
            print(f"Error: No such object: {name}", file=sys.stderr)
            return 1
        if container_path(name).exists():
            print("[]")
            return 0
        print("[]")
        print(
            f"Error response from daemon: No such container: {name}",
            file=sys.stderr,
        )
        return 1
    if cmd == "rm":
        name = args[-1]
        if (STATE / "no_such_socket").exists():
            print(
                "error during connect: connect: no such file or directory",
                file=sys.stderr,
            )
            return 1
        if (STATE / "fail_rm").exists():
            print("Error: daemon failed to remove", file=sys.stderr)
            return 1
        path = container_path(name)
        if not path.exists():
            print(f"Error: No such container: {name}", file=sys.stderr)
            return 1
        pid_file = pid_path(name)
        if pid_file.exists():
            try:
                os.kill(int(pid_file.read_text()), signal.SIGKILL)
            except (ProcessLookupError, ValueError):
                pass
            pid_file.unlink(missing_ok=True)
        path.unlink(missing_ok=True)
        state_path(name).unlink(missing_ok=True)
        return 0
    if cmd == "network":
        sub = args[1] if len(args) > 1 else ""
        netdir = STATE / "networks"
        netdir.mkdir(exist_ok=True)

        def net_path(net_name):
            return netdir / f"{net_name}.json"

        if sub == "ls":
            for path in sorted(netdir.iterdir()):
                if path.suffix == ".json":
                    print(path.stem)
            return 0
        if sub == "create":
            if (STATE / "fail_network_create").exists():
                print("Error response from daemon: network create failed", file=sys.stderr)
                return 1
            rest = args[2:]
            name = rest[-1]
            if net_path(name).exists():
                print(f"Error response from daemon: network with name {name} already exists", file=sys.stderr)
                return 1
            info = {
                "Name": name,
                "Id": "b" * 64,
                "Driver": "bridge",
                "Internal": False,
                "EnableIPv6": False,
                "Labels": {},
                "Options": {},
                "IPAM": {"Config": []},
            }
            index = 0
            config = {}
            while index < len(rest) - 1:
                flag = rest[index]
                if flag == "--driver":
                    info["Driver"] = rest[index + 1]
                    index += 2
                elif flag == "--subnet":
                    config["Subnet"] = rest[index + 1]
                    index += 2
                elif flag == "--gateway":
                    config["Gateway"] = rest[index + 1]
                    index += 2
                elif flag == "--opt":
                    key, _, value = rest[index + 1].partition("=")
                    info["Options"][key] = value
                    index += 2
                elif flag == "--label":
                    key, _, value = rest[index + 1].partition("=")
                    info["Labels"][key] = value
                    index += 2
                elif flag.startswith("--ipv6="):
                    info["EnableIPv6"] = not flag.endswith("=false")
                    index += 1
                else:
                    print(f"unsupported network create flag {flag}", file=sys.stderr)
                    return 1
            if config:
                info["IPAM"]["Config"].append(config)
            net_path(name).write_text(json.dumps(info))
            return 0
        if sub == "inspect":
            if (STATE / "fail_network_inspect").exists():
                print("Error response from daemon: inspect failed", file=sys.stderr)
                return 1
            name = args[-1]
            path = net_path(name)
            if not path.exists():
                print(f"Error response from daemon: No such network: {name}", file=sys.stderr)
                return 1
            print(path.read_text())
            return 0
        return 1
    if cmd != "run":
        return 1
    name = args[args.index("--name") + 1] if "--name" in args else "unknown"
    code = sys.stdin.buffer.read().decode("utf-8", errors="replace")
    if "hang_pull" in code:
        time.sleep(60)
        return 0
    marker = container_path(name)
    marker.write_text("x")
    pid_path(name).write_text(str(os.getpid()))
    if "hang_created" in code:
        finish(name, 0, status="created")
        time.sleep(60)
        return 0
    if "startup_fail" in code:
        marker.unlink(missing_ok=True)
        state_path(name).unlink(missing_ok=True)
        print("docker: Error response from daemon: OCI runtime error", file=sys.stderr)
        return 125
    if "break_daemon" in code:
        finish(name, 0)
        (STATE / "no_such_socket").write_text("1")
        print("ok", flush=True)
        return 0
    if "cli_fail" in code:
        marker.unlink(missing_ok=True)
        state_path(name).unlink(missing_ok=True)
        print("docker: Error: host path /var/lib/docker/overlay2 failed", file=sys.stderr)
        return 1
    if "sleep_long" in code:
        finish(name, 0, status="running")
        time.sleep(60)
        finish(name, 0)
        return 0
    if "sleep_short" in code:
        time.sleep(0.4)
        finish(name, 0)
        print("done", flush=True)
        return 0
    if "flood" in code:
        finish(name, 0)
        try:
            sys.stdout.buffer.write(b"x" * (1024 * 1024))
            sys.stdout.buffer.flush()
        except BrokenPipeError:
            pass
        return 0
    if "spoof" in code:
        finish(name, 125)
        print("docker: Error response from daemon: Cannot connect to the Docker daemon", file=sys.stderr)
        return 125
    if "state_error" in code:
        finish(name, 0, status="created", error="OCI runtime error: /host/path")
        return 125
    if "exit137" in code:
        finish(name, 137)
        return 137
    if "oom" in code:
        finish(name, 137, oom=True)
        return 137
    if "exit3" in code:
        finish(name, 3)
        print("boom", file=sys.stderr)
        return 3
    if "emit:" in code:
        finish(name, 0)
        mode, count, ch = code.split("emit:", 1)[1].split(":", 2)
        payload = ch[:1] * int(count)
        data = payload.encode("utf-8")
        stream = sys.stdout.buffer if mode != "stderr" else sys.stderr.buffer
        try:
            stream.write(data)
            stream.flush()
        except BrokenPipeError:
            pass
        return 0
    if "linger" in code:
        finish(name, 0)
        subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(5); print('late', flush=True)"]
        )
        print("parent-done", flush=True)
        return 0
    if "echo" in code:
        finish(name, 0)
        print("out:" + code.strip(), flush=True)
        print("err:" + code.strip(), file=sys.stderr, flush=True)
        return 0
    finish(name, 0)
    print("ok", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
'''

FAKE_IPTABLES = r'''#!/usr/bin/env -S python3 -S
import os
import sys

STATE_DIR = __STATE_DIR__
LOG = STATE_DIR + "/calls.txt"
STATE_FILE = STATE_DIR + "/state.txt"
DEFAULT_LINES = [
    "B\tINPUT,FORWARD,OUTPUT",
    "C\tINPUT",
    "C\tFORWARD",
    "R\tFORWARD\t-j\tDOCKER-USER",
    "C\tOUTPUT",
    "C\tDOCKER-USER",
]


def record():
    with open(LOG, "a") as handle:
        handle.write("\t".join(sys.argv[1:]) + "\n")


def load_state():
    if not os.path.exists(STATE_FILE):
        lines = list(DEFAULT_LINES)
    else:
        with open(STATE_FILE) as handle:
            lines = [line.rstrip("\n") for line in handle if line.strip()]
    builtin = []
    order = []
    chains = {}
    for line in lines:
        parts = line.split("\t")
        if parts[0] == "B":
            builtin = parts[1].split(",") if len(parts) > 1 and parts[1] else []
        elif parts[0] == "C":
            order.append(parts[1])
            chains[parts[1]] = []
        elif parts[0] == "R" and parts[1] in chains:
            chains[parts[1]].append(parts[2:])
    return builtin, order, chains


def save_state(builtin, order, chains):
    lines = ["B\t" + ",".join(builtin)]
    for name in order:
        lines.append("C\t" + name)
        for rule in chains[name]:
            lines.append("R\t" + name + "\t" + "\t".join(rule))
    with open(STATE_FILE, "w") as handle:
        handle.write("\n".join(lines) + "\n")


def main():
    record()
    args = sys.argv[1:]
    while args and args[0] == "-w":
        args = args[1:]
        if args and args[0].isdigit():
            args = args[1:]
    if len(args) >= 2 and args[0] == "-t":
        if args[1] != "filter":
            return 1
        args = args[2:]
    if not args:
        return 1
    action = args[0]
    if os.path.exists(STATE_DIR + "/fail"):
        print("iptables: simulated failure", file=sys.stderr)
        return 1
    if os.path.exists(STATE_DIR + "/fail_action"):
        with open(STATE_DIR + "/fail_action") as handle:
            if handle.read().strip() == action:
                print("iptables: simulated action failure", file=sys.stderr)
                return 1
    builtin, order, chains = load_state()
    if action == "-S":
        selected = args[1:] if len(args) > 1 else order
        for name in selected:
            if name not in chains:
                print(
                    "iptables: No chain/target/match by that name.",
                    file=sys.stderr,
                )
                return 1
            if name in builtin:
                print(f"-P {name} ACCEPT")
            else:
                print(f"-N {name}")
            for rule in chains[name]:
                print("-A " + name + " " + " ".join(rule))
        return 0
    if action == "-N" and len(args) == 2:
        name = args[1]
        if name in chains:
            print("iptables: Chain already exists.", file=sys.stderr)
            return 1
        order.append(name)
        chains[name] = []
        save_state(builtin, order, chains)
        return 0
    if len(args) < 2:
        return 1
    name = args[1]
    if name not in chains:
        print("iptables: No chain/target/match by that name.", file=sys.stderr)
        return 1
    if action == "-F":
        chains[name] = []
        save_state(builtin, order, chains)
        return 0
    if action == "-A":
        chains[name].append(args[2:])
        save_state(builtin, order, chains)
        return 0
    if action == "-I":
        if len(args) < 4:
            return 1
        try:
            position = int(args[2])
        except ValueError:
            return 1
        if position < 1 or position > len(chains[name]) + 1:
            print("iptables: Index of insertion too big.", file=sys.stderr)
            return 1
        chains[name].insert(position - 1, args[3:])
        save_state(builtin, order, chains)
        return 0
    if action == "-D":
        if len(args) == 3:
            try:
                position = int(args[2])
            except ValueError:
                return 1
            if position < 1 or position > len(chains[name]):
                print("iptables: Index of deletion too big.", file=sys.stderr)
                return 1
            del chains[name][position - 1]
            save_state(builtin, order, chains)
            return 0
        target = args[2:]
        if target in chains[name]:
            chains[name].remove(target)
            save_state(builtin, order, chains)
            return 0
        print("iptables: Bad rule (does a matching rule exist in that chain?).", file=sys.stderr)
        return 1
    if action == "-C":
        target = args[2:]
        return 0 if target in chains[name] else 1
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
'''

class SupervisorHarness(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.tmp.name)
        self.state = self.root / "state"
        (self.state / "containers").mkdir(parents=True)
        (self.state / "pids").mkdir(parents=True)
        (self.state / "states").mkdir(parents=True)
        (self.state / "networks").mkdir(parents=True)
        self.fake = self.root / "docker"
        self.fake.write_text(FAKE_DOCKER.replace("__STATE__", json.dumps(str(self.state))))
        self.fake.chmod(0o755)
        self.iptables_dir = self.state / "iptables"
        self.ip6tables_dir = self.state / "ip6tables"
        for directory in (self.iptables_dir, self.ip6tables_dir):
            directory.mkdir(parents=True)
        self.iptables = self.root / "iptables"
        self.ip6tables = self.root / "ip6tables"
        self.iptables.write_text(
            FAKE_IPTABLES.replace("__STATE_DIR__", json.dumps(str(self.iptables_dir)))
        )
        self.ip6tables.write_text(
            FAKE_IPTABLES.replace("__STATE_DIR__", json.dumps(str(self.ip6tables_dir)))
        )
        self.iptables.chmod(0o755)
        self.ip6tables.chmod(0o755)
        self.log = self.state / "calls.jsonl"
        self.supervisor = None
        self.config = None

    async def asyncTearDown(self):
        if self.supervisor is not None:
            await self.supervisor.close()
        self.tmp.cleanup()

    async def start(self, **overrides):
        config = supervisor_module.Config(
            socket_path=self.root / "sandbox.sock",
            docker_bin=str(self.fake),
            image=overrides.pop(
                "image", "maksut-python-sandbox@sha256:" + "a" * 64
            ),
            wall_deadline_secs=overrides.pop("wall_deadline_secs", 2.0),
            recovery_interval_secs=overrides.pop("recovery_interval_secs", 1.0),
            probe_timeout_secs=overrides.pop("probe_timeout_secs", 10.0),
            iptables_bin=str(self.iptables),
            ip6tables_bin=str(self.ip6tables),
            **overrides,
        )
        config.validate()
        self.config = config
        self.supervisor = supervisor_module.Supervisor(config)
        await self.supervisor.start()
        return self.supervisor

    def calls(self):
        if not self.log.exists():
            return []
        return [json.loads(line) for line in self.log.read_text().splitlines() if line]

    def run_calls(self):
        return [call for call in self.calls() if call and call[0] == "run"]

    def network_calls(self):
        return [
            call
            for call in self.calls()
            if len(call) >= 2 and call[0] == "network"
        ]

    def iptables_calls(self, family="v4"):
        directory = self.iptables_dir if family == "v4" else self.ip6tables_dir
        log = directory / "calls.txt"
        if not log.exists():
            return []
        return [line.split("\t") for line in log.read_text().splitlines() if line]

    def iptables_actions(self, family="v4"):
        actions = []
        for call in self.iptables_calls(family):
            args = list(call)
            while args and args[0] == "-w":
                args = args[1:]
                if args and args[0].isdigit():
                    args = args[1:]
            if len(args) >= 2 and args[0] == "-t":
                args = args[2:]
            if args:
                actions.append(args)
        return actions

    def iptables_state(self, family="v4"):
        directory = self.iptables_dir if family == "v4" else self.ip6tables_dir
        state_file = directory / "state.txt"
        if not state_file.exists():
            return None
        builtin = []
        order = []
        chains = {}
        for line in state_file.read_text().splitlines():
            parts = line.split("\t")
            if parts[0] == "B":
                builtin = parts[1].split(",") if len(parts) > 1 and parts[1] else []
            elif parts[0] == "C":
                order.append(parts[1])
                chains[parts[1]] = []
            elif parts[0] == "R":
                chains[parts[1]].append(parts[2:])
        return {"builtin": builtin, "order": order, "chains": chains}

    def set_iptables_state(self, family, state):
        directory = self.iptables_dir if family == "v4" else self.ip6tables_dir
        lines = ["B\t" + ",".join(state.get("builtin", []))]
        for name in state.get("order", list(state["chains"])):
            lines.append("C\t" + name)
            for rule in state["chains"][name]:
                lines.append("R\t" + name + "\t" + "\t".join(rule))
        (directory / "state.txt").write_text("\n".join(lines) + "\n")

    def seed_network(
        self,
        name,
        subnet=None,
        driver="bridge",
        labels=None,
        options=None,
        network_id=None,
    ):
        info = {
            "Name": name,
            "Id": network_id if network_id is not None else "c" * 64,
            "Driver": driver,
            "Internal": False,
            "EnableIPv6": False,
            "Labels": labels or {},
            "Options": options or {},
            "IPAM": {"Config": []},
        }
        if subnet is not None:
            info["IPAM"]["Config"].append({"Subnet": subnet})
        (self.state / "networks" / f"{name}.json").write_text(json.dumps(info))

    async def send_raw(self, payload: bytes, timeout: float = 3.0):
        reader, writer = await asyncio.open_unix_connection(str(self.config.socket_path))
        writer.write(payload)
        await writer.drain()
        try:
            line = await asyncio.wait_for(reader.readline(), timeout=timeout)
        finally:
            writer.close()
            await writer.wait_closed()
        return line

    async def send(self, request: dict, timeout: float = 3.0):
        line = await self.send_raw((json.dumps(request) + "\n").encode("utf-8"), timeout)
        self.assertTrue(line.endswith(b"\n"), line)
        return json.loads(line.decode("utf-8"))

    def request(self, code: str, request_id: str = "req-1", **extra):
        value = {
            "version": 1,
            "request_id": request_id,
            "chat_id": -100,
            "user_id": 7,
            "code": code,
        }
        value.update(extra)
        return value

    def run_flags(self, call):
        return call[: call.index("--name")]

    def stale_name(self, suffix="0" * 24):
        return f"maksut-python-{suffix}"

    async def wait_until(self, predicate, timeout=3.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if predicate():
                return
            await asyncio.sleep(0.05)
        self.fail("condition not reached before timeout")


class BoundedCommandTests(unittest.TestCase):
    def test_run_command_drains_pipes_past_cap_both_streams(self):
        result = runtime_module.run_command(
            sys.executable,
            [
                "-c",
                "import sys; sys.stdout.write('x' * 200000); sys.stderr.write('y' * 200000)",
            ],
            timeout=3.0,
            cap=512,
        )
        self.assertIsNotNone(result)
        code, stdout, stderr = result
        self.assertEqual(code, 0)
        self.assertEqual(len(stdout), 512)
        self.assertEqual(len(stderr), 512)
        self.assertEqual(stdout, b"x" * 512)
        self.assertEqual(stderr, b"y" * 512)


class BoundedPipeTests(unittest.TestCase):
    def test_read_bounded_pipe_stops_without_eof(self):
        read_fd, write_fd = os.pipe()
        reader = os.fdopen(read_fd, "rb", buffering=0)
        stop = threading.Event()
        done = threading.Event()
        capture = runtime_module.Capture(cap=64)
        sink = bytearray()
        thread = threading.Thread(
            target=runtime_module.read_bounded_pipe,
            args=(reader, capture, sink, done, stop),
            daemon=True,
        )
        thread.start()
        try:
            time.sleep(0.1)
            self.assertTrue(thread.is_alive())
            stop.set()
            thread.join(timeout=1.0)
            self.assertFalse(thread.is_alive())
            self.assertTrue(done.is_set())
        finally:
            stop.set()
            reader.close()
            os.close(write_fd)


class RequestValidationTests(unittest.TestCase):
    def test_lone_surrogate_code_returns_none(self):
        value = {
            "version": 1,
            "request_id": "r",
            "chat_id": 1,
            "user_id": 2,
            "code": "\ud800",
        }
        self.assertIsNone(runtime_module.validate_request(value, 1024))


class DestroyConfirmationTests(unittest.TestCase):
    def _fake(self, tmp: str, message: str) -> str:
        path = pathlib.Path(tmp) / "docker"
        path.write_text(
            "#!/usr/bin/env python3\nimport sys\n"
            f"print({message!r}, file=sys.stderr)\nsys.exit(1)\n"
        )
        path.chmod(0o755)
        return str(path)

    def test_only_no_such_object_confirms_destroy(self):
        name = "maksut-python-" + "0" * 24
        with tempfile.TemporaryDirectory() as tmp:
            socket_fake = self._fake(
                tmp, "error during connect: connect: no such file or directory"
            )
            self.assertFalse(
                runtime_module.destroy_container(socket_fake, name, 1.0)
            )
            not_found_fake = self._fake(tmp, "Error: container not found")
            self.assertFalse(
                runtime_module.destroy_container(not_found_fake, name, 1.0)
            )
            missing_fake = self._fake(tmp, f"Error: No such object: {name}")
            self.assertTrue(
                runtime_module.destroy_container(missing_fake, name, 1.0)
            )
            missing_container_fake = self._fake(
                tmp,
                f"[]\nError response from daemon: No such container: {name}",
            )
            self.assertTrue(
                runtime_module.destroy_container(missing_container_fake, name, 1.0)
            )


class ConfigDigestTests(unittest.TestCase):
    def test_image_must_be_digest_pinned(self):
        base = {
            "socket_path": pathlib.Path("/tmp/sandbox.sock"),
            "docker_bin": "/usr/bin/docker",
        }
        for bad in (
            "maksut-python-sandbox:v1",
            "maksut-python-sandbox",
            "maksut-python-sandbox@sha256:abc",
            "maksut-python-sandbox@sha256:" + "A" * 64,
            "maksut-python-sandbox:v1@sha256:" + "a" * 64,
        ):
            config = supervisor_module.Config(image=bad, **base)
            with self.assertRaises(ValueError):
                config.validate()
        for good in (
            "sha256:" + "a" * 64,
            "maksut-python-sandbox@sha256:" + "a" * 64,
            "registry:5000/ns/maksut@sha256:" + "a" * 64,
        ):
            supervisor_module.Config(image=good, **base).validate()

    def test_host_public_ips_validation_and_arg_sources(self):
        base = {
            "socket_path": pathlib.Path("/tmp/sandbox.sock"),
            "docker_bin": "/usr/bin/docker",
            "image": "sha256:" + "a" * 64,
        }
        for bad in (
            ("192.168.1.2",),
            ("93.100.194.40", "93.100.194.40"),
            ("server.labile.cc",),
            tuple(f"93.100.194.{index}" for index in range(65)),
        ):
            with self.assertRaises(ValueError, msg=bad):
                supervisor_module.Config(host_public_ips=bad, **base).validate()
        supervisor_module.Config(
            host_public_ips=("93.100.194.40",), **base
        ).validate()
        argv = ["--socket", "/tmp/sock", "--image", "sha256:" + "a" * 64]
        with mock.patch.dict(
            os.environ,
            {"MAKSUT_SANDBOX_HOST_PUBLIC_IPS": "93.100.194.40, 8.8.8.8"},
        ):
            parsed = supervisor_module.Config.from_args(argv)
            self.assertEqual(parsed.host_public_ips, ("93.100.194.40", "8.8.8.8"))
        with mock.patch.dict(
            os.environ, {"MAKSUT_SANDBOX_HOST_PUBLIC_IPS": "1.1.1.1"}
        ):
            parsed = supervisor_module.Config.from_args(
                [*argv, "--host-public-ip", "93.100.194.40"]
            )
            self.assertEqual(parsed.host_public_ips, ("93.100.194.40",))
        with self.assertRaises(ValueError):
            supervisor_module.Config.from_args(
                [*argv, "--host-public-ip", "192.168.1.2"]
            )


class ProtocolAndSchemaTests(SupervisorHarness):
    async def test_valid_request_runs_fixed_flags_and_echoes_id(self):
        await self.start()
        response = await self.send(self.request("echo hi", request_id="abc-1"))
        self.assertEqual(response["request_id"], "abc-1")
        self.assertEqual(response["category"], "ok")
        self.assertEqual(response["exit_code"], 0)
        self.assertIn("out:echo hi", response["stdout"])
        self.assertIn("err:echo hi", response["stderr"])
        calls = self.run_calls()
        self.assertEqual(len(calls), 1)
        call = calls[0]
        self.assertIn("--runtime=runsc", call)
        self.assertIn("--pull=never", call)
        self.assertIn(self.config.image, call)
        self.assertNotIn("--rm", call)
        self.assertIn("--label=maksut.python_sandbox=1", call)
        for flag in (
            "--log-driver=none",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--user=65534:65534",
            "--cpus=1",
            "--memory=512m",
            "--pids-limit=64",
        ):
            self.assertIn(flag, call, flag)
        self.assertTrue(any(str(arg).startswith("--tmpfs=/tmp:") for arg in call))
        self.assertIn("python3", call)
        self.assertIn("-I", call)
        self.assertIn("-B", call)
        self.assertNotIn("--network=bridge", call)
        self.assertNotIn("--privileged", call)
        self.assertFalse(any(str(arg).startswith("--volume") or str(arg).startswith("-v") for arg in call))
        self.assertFalse(any(str(arg).startswith("--env") or str(arg).startswith("-e") for arg in call))

    async def test_lone_surrogate_code_is_rejected_without_crashing(self):
        await self.start()
        payload = (
            b'{"version":1,"request_id":"surrogate","chat_id":-100,'
            b'"user_id":7,"code":"\\ud800"}\n'
        )
        closed = await self.send_raw(payload)
        self.assertEqual(closed, b"")
        self.assertEqual(self.run_calls(), [])
        after = await self.send(self.request("echo after"))
        self.assertEqual(after["category"], "ok")

    async def test_schema_violations_never_execute(self):
        await self.start()
        bad_requests = [
            self.request("x", extra="not allowed"),
            self.request("x", image="evil"),
            self.request("x", runtime="runc"),
            self.request("x", mounts=["/:/host"]),
            self.request("x", env={"KEY": "x"}),
            self.request("x", timeout=999),
            self.request("x", container_name="fixed"),
            self.request("x", command=["sh"]),
            {"version": 1, "request_id": "r", "code": "x"},
            self.request("x", version=2),
            self.request("x", request_id="bad id with spaces"),
            self.request("x", chat_id=True),
            self.request("x", user_id="7"),
            self.request("x", public_egress="true"),
            self.request("x", public_egress=1),
            {"version": 1, "request_id": "r", "chat_id": 1, "user_id": 2, "code": 42},
            self.request("x" * (32 * 1024 + 1)),
        ]
        for request in bad_requests:
            line = await self.send_raw((json.dumps(request) + "\n").encode("utf-8"))
            self.assertEqual(line, b"", request)
        not_json = await self.send_raw(b"{not json}\n")
        self.assertEqual(not_json, b"")
        self.assertEqual(self.run_calls(), [])

    async def test_code_boundary_is_exact_in_bytes(self):
        await self.start(max_code_bytes=1024)
        exact = "a" * 1024
        response = await self.send(self.request(exact, request_id="exact"))
        self.assertEqual(response["category"], "ok")
        over = "a" * 1025
        closed = await self.send_raw((json.dumps(self.request(over)) + "\n").encode("utf-8"))
        self.assertEqual(closed, b"")
        self.assertEqual(len(self.run_calls()), 1)


class PublicEgressTests(SupervisorHarness):
    async def test_default_off_keeps_network_none_and_no_network_commands(self):
        supervisor = await self.start()
        self.assertTrue(supervisor.healthy)
        response = await self.send(self.request("echo ok"))
        self.assertEqual(response["category"], "ok")
        self.assertEqual(self.network_calls(), [])
        self.assertEqual(self.iptables_calls("v4"), [])
        self.assertEqual(self.iptables_calls("v6"), [])
        run = self.run_calls()[0]
        self.assertIn("--network=none", run)
        self.assertNotIn(f"--network={policy_module.EGRESS_NETWORK}", run)
        self.assertFalse(any(str(arg).startswith("--dns=") for arg in run))

    async def test_public_request_refused_when_config_off(self):
        supervisor = await self.start()
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertFalse(supervisor.healthy)
        self.assertEqual(self.run_calls(), [])
        self.assertEqual(self.network_calls(), [])

    async def test_public_egress_sets_up_network_and_firewall_before_healthy(self):
        supervisor = await self.start(public_egress=True)
        self.assertTrue(supervisor.healthy)
        creates = [call for call in self.network_calls() if call[1] == "create"]
        self.assertEqual(len(creates), 1)
        create = creates[0]
        self.assertEqual(
            create[create.index("--subnet") + 1], policy_module.EGRESS_SUBNET
        )
        self.assertEqual(
            create[create.index("--gateway") + 1], policy_module.EGRESS_GATEWAY
        )
        self.assertIn("--ipv6=false", create)
        self.assertIn(
            f"com.docker.network.bridge.name={policy_module.EGRESS_BRIDGE}", create
        )
        self.assertIn("com.docker.network.bridge.enable_icc=false", create)
        self.assertIn(
            f"{policy_module.EGRESS_NETWORK_LABEL}=1", create
        )
        network_file = (
            self.state / "networks" / f"{policy_module.EGRESS_NETWORK}.json"
        )
        self.assertTrue(network_file.exists())
        network = json.loads(network_file.read_text())
        self.assertEqual(network["Driver"], "bridge")
        self.assertEqual(network["Labels"][policy_module.EGRESS_NETWORK_LABEL], "1")
        self.assertEqual(
            network["Options"]["com.docker.network.bridge.name"],
            policy_module.EGRESS_BRIDGE,
        )
        self.assertEqual(
            network["Options"]["com.docker.network.bridge.enable_icc"], "false"
        )
        self.assertEqual(
            network["IPAM"]["Config"],
            [
                {
                    "Subnet": policy_module.EGRESS_SUBNET,
                    "Gateway": policy_module.EGRESS_GATEWAY,
                }
            ],
        )
        self.assertFalse(network["EnableIPv6"])

        bridge = policy_module.EGRESS_BRIDGE
        forward_jump = ["-i", bridge, "-j", policy_module.FORWARD_CHAIN]
        input_jump = ["-i", bridge, "-j", policy_module.INPUT_CHAIN]
        v4 = self.iptables_state("v4")
        self.assertEqual(v4["chains"]["FORWARD"][0], ["-j", "DOCKER-USER"])
        self.assertEqual(v4["chains"]["DOCKER-USER"][0], forward_jump)
        self.assertEqual(v4["chains"]["INPUT"][0], input_jump)
        self.assertEqual(
            v4["chains"][policy_module.FORWARD_CHAIN],
            [list(rule) for rule in policy_module.forward_rules()],
        )
        self.assertEqual(
            v4["chains"][policy_module.INPUT_CHAIN],
            [list(rule) for rule in policy_module.input_rules()],
        )
        v6 = self.iptables_state("v6")
        self.assertEqual(
            v6["chains"]["FORWARD"][0],
            ["-i", bridge, "-j", policy_module.FORWARD_CHAIN6],
        )
        self.assertEqual(
            v6["chains"]["INPUT"][0],
            ["-i", bridge, "-j", policy_module.INPUT_CHAIN6],
        )
        self.assertEqual(
            v6["chains"][policy_module.FORWARD_CHAIN6],
            [list(rule) for rule in policy_module.deny_rules()],
        )
        self.assertEqual(
            v6["chains"][policy_module.INPUT_CHAIN6],
            [list(rule) for rule in policy_module.deny_rules()],
        )

        response = await self.send(self.request("echo egress", public_egress=True))
        self.assertEqual(response["category"], "ok")
        run = self.run_calls()[0]
        self.assertIn(f"--network={policy_module.EGRESS_NETWORK}", run)
        self.assertNotIn("--network=none", run)
        for server in policy_module.DEFAULT_DNS_SERVERS:
            self.assertIn(f"--dns={server}", run)
        self.assertEqual(
            sum(1 for arg in run if str(arg).startswith("--network")), 1
        )

        none_response = await self.send(self.request("echo none"))
        self.assertEqual(none_response["category"], "ok")
        none_run = self.run_calls()[1]
        self.assertIn("--network=none", none_run)
        self.assertFalse(
            any(str(arg).startswith("--dns=") for arg in none_run)
        )

    async def test_public_egress_restart_is_idempotent(self):
        await self.start(public_egress=True)
        self.assertTrue(self.supervisor.healthy)
        response = await self.send(self.request("echo first", public_egress=True))
        self.assertEqual(response["category"], "ok")
        network_before = (
            self.state / "networks" / f"{policy_module.EGRESS_NETWORK}.json"
        ).read_text()
        v4_before = self.iptables_state("v4")
        v6_before = self.iptables_state("v6")
        mutations_before = (
            [
                call
                for call in self.iptables_calls("v4")
                if call and call[0] in ("-A", "-I", "-D", "-N", "-F")
            ],
            [
                call
                for call in self.iptables_calls("v6")
                if call and call[0] in ("-A", "-I", "-D", "-N", "-F")
            ],
        )
        creates_before = len(
            [call for call in self.network_calls() if call[1] == "create"]
        )
        await self.supervisor.close()
        self.supervisor = None
        supervisor = await self.start(public_egress=True)
        self.assertTrue(supervisor.healthy)
        self.assertEqual(
            (
                self.state
                / "networks"
                / f"{policy_module.EGRESS_NETWORK}.json"
            ).read_text(),
            network_before,
        )
        self.assertEqual(self.iptables_state("v4"), v4_before)
        self.assertEqual(self.iptables_state("v6"), v6_before)
        self.assertEqual(
            len([call for call in self.network_calls() if call[1] == "create"]),
            creates_before,
        )
        mutations_after = (
            [
                call
                for call in self.iptables_calls("v4")
                if call and call[0] in ("-A", "-I", "-D", "-N", "-F")
            ],
            [
                call
                for call in self.iptables_calls("v6")
                if call and call[0] in ("-A", "-I", "-D", "-N", "-F")
            ],
        )
        self.assertEqual(mutations_after, mutations_before)
        again = await self.send(self.request("echo second", public_egress=True))
        self.assertEqual(again["category"], "ok")

    async def test_public_egress_network_conflict_fails_closed(self):
        self.seed_network("other-net", subnet=policy_module.EGRESS_SUBNET)
        supervisor = await self.start(public_egress=True)
        self.assertFalse(supervisor.healthy)
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.run_calls(), [])
        self.assertEqual(
            [call for call in self.network_calls() if call[1] == "create"], []
        )
        self.assertFalse(
            (
                self.state
                / "networks"
                / f"{policy_module.EGRESS_NETWORK}.json"
            ).exists()
        )
        self.assertEqual(self.iptables_calls("v4"), [])

    async def test_public_egress_wrong_existing_network_fails_closed(self):
        self.seed_network(
            policy_module.EGRESS_NETWORK,
            subnet="10.99.0.0/24",
            labels={},
        )
        before = (
            self.state / "networks" / f"{policy_module.EGRESS_NETWORK}.json"
        ).read_text()
        supervisor = await self.start(public_egress=True)
        self.assertFalse(supervisor.healthy)
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.run_calls(), [])
        self.assertEqual(
            (
                self.state / "networks" / f"{policy_module.EGRESS_NETWORK}.json"
            ).read_text(),
            before,
        )
        self.assertEqual(self.iptables_calls("v4"), [])

    async def test_public_egress_firewall_failure_fails_closed(self):
        (self.iptables_dir / "fail").write_text("1")
        supervisor = await self.start(public_egress=True)
        self.assertFalse(supervisor.healthy)
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.run_calls(), [])

    async def test_public_egress_network_create_failure_fails_closed(self):
        (self.state / "fail_network_create").write_text("1")
        supervisor = await self.start(public_egress=True)
        self.assertFalse(supervisor.healthy)
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.run_calls(), [])
        self.assertEqual(self.iptables_calls("v4"), [])

    async def test_missing_chains_install_guard_before_create_and_sweep_stale(self):
        stale = self.stale_name()
        (self.state / "containers" / stale).write_text("x")
        (self.state / "states" / f"{stale}.json").write_text(
            json.dumps(
                {
                    "Status": "running",
                    "ExitCode": 0,
                    "OOMKilled": False,
                    "Error": "",
                    "StartedAt": "2026-12-15T00:00:00Z",
                }
            )
        )
        supervisor = await self.start(public_egress=True)
        self.assertTrue(supervisor.healthy)
        self.assertFalse((self.state / "containers" / stale).exists())
        bridge = policy_module.EGRESS_BRIDGE
        guard = ["-i", bridge, "-j", "DROP"]

        def first(actions, predicate):
            for index, action in enumerate(actions):
                if predicate(action):
                    return index
            return None

        for family, parent, target in (
            ("v4", "DOCKER-USER", policy_module.FORWARD_CHAIN),
            ("v4", "INPUT", policy_module.INPUT_CHAIN),
            ("v6", "FORWARD", policy_module.FORWARD_CHAIN6),
            ("v6", "INPUT", policy_module.INPUT_CHAIN6),
        ):
            actions = self.iptables_actions(family)
            guard_index = first(
                actions,
                lambda action, parent=parent: action
                == ["-I", parent, "1", *guard],
            )
            target_index = first(
                actions,
                lambda action, target=target: action
                in (["-N", target], ["-F", target]),
            )
            append_index = first(
                actions,
                lambda action, target=target: action[:2]
                == ["-A", target],
            )
            self.assertIsNotNone(guard_index, (family, parent))
            self.assertIsNotNone(target_index, (family, parent, target))
            self.assertIsNotNone(append_index, (family, parent, target))
            self.assertLess(guard_index, target_index)
            self.assertLess(guard_index, append_index)

    async def test_host_public_ip_is_dropped_before_public_allow(self):
        host_ip = "93.100.194.40"
        supervisor = await self.start(
            public_egress=True, host_public_ips=(host_ip,)
        )
        self.assertTrue(supervisor.healthy)
        chain = self.iptables_state("v4")["chains"][policy_module.FORWARD_CHAIN]
        drop = ["-d", f"{host_ip}/32", "-j", "DROP"]
        allow = ["-p", "tcp", "-j", "ACCEPT"]
        self.assertIn(drop, chain)
        self.assertLess(chain.index(drop), chain.index(allow))

    async def test_public_docker_network_is_denied_and_snapshot_drift_fails_closed(self):
        self.seed_network(
            "public-net",
            subnet="93.184.216.0/24",
            options={"com.docker.network.bridge.name": "br-pubnet"},
            network_id="d" * 64,
        )
        supervisor = await self.start(
            public_egress=True, host_public_ips=("93.100.194.40",)
        )
        self.assertTrue(supervisor.healthy)
        scope = policy_module.normalize_scope(
            policy_module.EgressScope(
                host_public_ips=("93.100.194.40",),
                other_network_cidrs=("93.184.216.0/24",),
                other_network_interfaces=("br-pubnet",),
            )
        )
        chain = self.iptables_state("v4")["chains"][policy_module.FORWARD_CHAIN]
        self.assertEqual(
            chain, [list(rule) for rule in policy_module.forward_rules(scope)]
        )
        drop = ["-d", "93.184.216.0/24", "-j", "DROP"]
        interface = ["-o", "br-pubnet", "-j", "DROP"]
        allow = ["-p", "tcp", "-j", "ACCEPT"]
        self.assertIn(drop, chain)
        self.assertIn(interface, chain)
        self.assertLess(chain.index(drop), chain.index(allow))
        self.assertLess(chain.index(interface), chain.index(allow))

        self.seed_network(
            "public-net-2",
            subnet="93.184.217.0/24",
            options={"com.docker.network.bridge.name": "br-pubnet2"},
            network_id="e" * 64,
        )
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertFalse(supervisor.healthy)
        self.assertEqual(self.run_calls(), [])
        self.assertTrue(await supervisor.recover(timeout=10.0))
        scope = policy_module.normalize_scope(
            policy_module.EgressScope(
                host_public_ips=("93.100.194.40",),
                other_network_cidrs=(
                    "93.184.216.0/24",
                    "93.184.217.0/24",
                ),
                other_network_interfaces=("br-pubnet", "br-pubnet2"),
            )
        )
        chain = self.iptables_state("v4")["chains"][policy_module.FORWARD_CHAIN]
        self.assertEqual(
            chain, [list(rule) for rule in policy_module.forward_rules(scope)]
        )

    async def test_concurrent_ensure_egress_mutations_are_serialized(self):
        results = await asyncio.gather(
            *(
                asyncio.to_thread(
                    network_module.ensure_egress,
                    str(self.fake),
                    str(self.iptables),
                    str(self.ip6tables),
                    10.0,
                    (),
                )
                for _ in range(4)
            )
        )
        self.assertTrue(all(results), results)
        state = self.iptables_state("v4")
        self.assertEqual(
            state["chains"][policy_module.FORWARD_CHAIN],
            [list(rule) for rule in policy_module.forward_rules()],
        )
        guard = ["-i", policy_module.EGRESS_BRIDGE, "-j", "DROP"]
        for chain in ("DOCKER-USER", "INPUT", "FORWARD"):
            self.assertNotIn(guard, state["chains"][chain])
        self.assertTrue(
            network_module.verify_egress(
                str(self.fake),
                str(self.iptables),
                str(self.ip6tables),
                5.0,
                (),
            )
        )

    async def test_public_egress_policy_drift_refuses_and_recovers(self):
        supervisor = await self.start(public_egress=True)
        self.assertTrue(supervisor.healthy)
        drifted = self.iptables_state("v4")
        drifted["chains"]["DOCKER-USER"] = []
        self.set_iptables_state("v4", drifted)
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertFalse(supervisor.healthy)
        self.assertEqual(self.run_calls(), [])
        self.assertTrue(await supervisor.recover(timeout=10.0))
        self.assertTrue(supervisor.healthy)
        restored = await self.send(self.request("echo restored", public_egress=True))
        self.assertEqual(restored["category"], "ok")
        v4 = self.iptables_state("v4")
        self.assertEqual(
            v4["chains"]["DOCKER-USER"][0],
            ["-i", policy_module.EGRESS_BRIDGE, "-j", policy_module.FORWARD_CHAIN],
        )


class ContainerListingTests(SupervisorHarness):
    async def test_container_listing_accepts_exact_limit(self):
        (self.state / "ps_extra").write_text("32")
        names = runtime_module.list_containers(str(self.fake), 1.0)
        self.assertIsNotNone(names)
        self.assertEqual(len(names), 32)

    async def test_container_listing_overflow_fails_closed(self):
        (self.state / "ps_extra").write_text("33")
        self.assertIsNone(runtime_module.list_containers(str(self.fake), 1.0))

    async def test_container_listing_overflow_keeps_backend_unhealthy(self):
        (self.state / "ps_extra").write_text("33")
        supervisor = await self.start(recovery_interval_secs=5.0)
        self.assertFalse(supervisor.healthy)
        response = await self.send(self.request("echo blocked"))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.run_calls(), [])


class LifecycleTests(SupervisorHarness):
    async def test_nonzero_exit_returns_bounded_output(self):
        await self.start()
        response = await self.send(self.request("exit3"))
        self.assertEqual(response["category"], "nonzero_exit")
        self.assertEqual(response["exit_code"], 3)
        self.assertEqual(response["stderr"].strip(), "boom")
        self.assertEqual(list((self.state / "containers").iterdir()), [])

    async def test_timeout_destroys_container_and_frees_slot(self):
        await self.start(wall_deadline_secs=1.0)
        started = time.monotonic()
        response = await self.send(self.request("sleep_long"), timeout=4.0)
        elapsed = time.monotonic() - started
        self.assertEqual(response["category"], "timeout")
        self.assertLess(elapsed, 1.8)
        self.assertTrue(self.supervisor.healthy)
        self.assertEqual(self.supervisor.busy, 0)
        self.assertEqual(list((self.state / "containers").iterdir()), [])
        second = await self.send(self.request("echo after", request_id="after"))
        self.assertEqual(second["category"], "ok")

    async def test_timeout_before_container_start_is_startup_failed_and_unhealthy(self):
        await self.start(wall_deadline_secs=1.0, recovery_interval_secs=5.0)
        response = await self.send(self.request("hang_pull"), timeout=4.0)
        self.assertEqual(response["category"], "startup_failed")
        self.assertEqual(response["stdout"], "")
        self.assertEqual(response["stderr"], "")
        self.assertFalse(self.supervisor.healthy)
        self.assertEqual(self.supervisor.busy, 0)
        self.assertEqual(len(self.supervisor.orphans), 0)
        runs_before = len(self.run_calls())
        blocked = await self.send(self.request("echo blocked"))
        self.assertEqual(blocked["category"], "unhealthy")
        self.assertEqual(len(self.run_calls()), runs_before)

    async def test_timeout_in_created_state_is_startup_failed_and_unhealthy(self):
        await self.start(wall_deadline_secs=1.0, recovery_interval_secs=5.0)
        response = await self.send(self.request("hang_created"), timeout=4.0)
        self.assertEqual(response["category"], "startup_failed")
        self.assertEqual(response["stdout"], "")
        self.assertEqual(response["stderr"], "")
        self.assertFalse(self.supervisor.healthy)
        self.assertEqual(self.supervisor.busy, 0)
        self.assertEqual(list((self.state / "containers").iterdir()), [])
        self.assertEqual(len(self.supervisor.orphans), 0)
        runs_before = len(self.run_calls())
        blocked = await self.send(self.request("echo blocked"))
        self.assertEqual(blocked["category"], "unhealthy")
        self.assertEqual(len(self.run_calls()), runs_before)

    async def test_output_limit_destroys_container_and_bounds_combined(self):
        await self.start(max_output_bytes=1024)
        response = await self.send(self.request("flood"), timeout=4.0)
        self.assertEqual(response["category"], "output_limit")
        self.assertTrue(response["truncated"])
        combined = len(response["stdout"].encode("utf-8")) + len(response["stderr"].encode("utf-8"))
        self.assertLessEqual(combined, 1024)
        self.assertEqual(list((self.state / "containers").iterdir()), [])

    async def test_output_exact_boundary_is_not_truncated(self):
        await self.start(max_output_bytes=1024)
        response = await self.send(self.request("emit:ascii:1024:x"))
        self.assertEqual(response["category"], "ok")
        self.assertFalse(response["truncated"])
        self.assertEqual(len(response["stdout"]), 1024)
        over = await self.send(self.request("emit:ascii:1025:x"))
        self.assertEqual(over["category"], "output_limit")
        self.assertTrue(over["truncated"])

    async def test_utf8_output_truncates_on_char_boundary(self):
        await self.start(max_output_bytes=1024)
        response = await self.send(self.request("emit:utf:600:ж"))
        self.assertEqual(response["category"], "output_limit")
        combined = len(response["stdout"].encode("utf-8")) + len(response["stderr"].encode("utf-8"))
        self.assertLessEqual(combined, 1024)
        self.assertNotIn("\ufffd", response["stdout"])

    async def test_descendant_holding_stdout_does_not_hang_response(self):
        await self.start(wall_deadline_secs=2.0)
        baseline = {thread.ident for thread in threading.enumerate() if thread.daemon}
        started = time.monotonic()
        response = await self.send(self.request("linger"), timeout=3.0)
        elapsed = time.monotonic() - started
        self.assertEqual(response["category"], "ok")
        self.assertIn("parent-done", response["stdout"])
        self.assertLess(elapsed, 1.5)
        self.assertEqual(list((self.state / "containers").iterdir()), [])
        self.assertEqual(self.supervisor.busy, 0)
        await self.wait_until(
            lambda: not [
                thread
                for thread in threading.enumerate()
                if thread.daemon and thread.ident not in baseline
            ],
            timeout=1.0,
        )

    async def test_user_stderr_and_exit_125_cannot_mark_backend_unhealthy(self):
        await self.start()
        response = await self.send(self.request("spoof"))
        self.assertEqual(response["category"], "nonzero_exit")
        self.assertEqual(response["exit_code"], 125)
        self.assertIn("Error response from daemon", response["stderr"])
        self.assertTrue(self.supervisor.healthy)
        after = await self.send(self.request("echo after"))
        self.assertEqual(after["category"], "ok")

    async def test_exit_137_without_oom_flag_is_nonzero_exit(self):
        await self.start()
        response = await self.send(self.request("exit137"))
        self.assertEqual(response["category"], "nonzero_exit")
        self.assertEqual(response["exit_code"], 137)
        self.assertTrue(self.supervisor.healthy)

    async def test_missing_container_is_startup_failed_without_raw_docker_stderr(self):
        await self.start()
        response = await self.send(self.request("cli_fail"))
        self.assertEqual(response["category"], "startup_failed")
        self.assertEqual(response["stdout"], "")
        self.assertEqual(response["stderr"], "")
        self.assertNotIn("/var/lib/docker", json.dumps(response))
        self.assertFalse(self.supervisor.healthy)
        runs_before = len(self.run_calls())
        blocked = await self.send(self.request("echo blocked"))
        self.assertEqual(blocked["category"], "unhealthy")
        self.assertEqual(len(self.run_calls()), runs_before)

    async def test_state_error_is_startup_failed_and_preserves_health_scope(self):
        await self.start()
        response = await self.send(self.request("state_error"))
        self.assertEqual(response["category"], "startup_failed")
        self.assertEqual(response["stdout"], "")
        self.assertEqual(response["stderr"], "")
        self.assertNotIn("/host/path", json.dumps(response))
        self.assertFalse(self.supervisor.healthy)

    async def test_memory_limit_category(self):
        await self.start()
        response = await self.send(self.request("oom"))
        self.assertEqual(response["category"], "memory_limit")

    async def test_startup_failure_marks_unhealthy_without_leaking_runtime_text(self):
        await self.start()
        response = await self.send(self.request("startup_fail"))
        self.assertEqual(response["category"], "startup_failed")
        self.assertEqual(response["stdout"], "")
        self.assertEqual(response["stderr"], "")
        self.assertNotIn("docker", json.dumps(response).lower())
        self.assertFalse(self.supervisor.healthy)
        runs_before = len(self.run_calls())
        second = await self.send(self.request("echo blocked"))
        self.assertEqual(second["category"], "unhealthy")
        self.assertEqual(len(self.run_calls()), runs_before)
        self.assertNotIn("pinned", json.dumps(second))

    async def test_cleanup_failure_holds_slot_until_recovery_confirms(self):
        await self.start(recovery_interval_secs=1.0)
        (self.state / "keep_marker").write_text("1")
        (self.state / "fail_rm").write_text("1")
        response = await self.send(self.request("echo first"))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.supervisor.busy, 1)
        self.assertEqual(len(self.supervisor.orphans), 1)
        runs_before = len(self.run_calls())
        blocked = await self.send(self.request("echo blocked"))
        self.assertEqual(blocked["category"], "unhealthy")
        self.assertEqual(len(self.run_calls()), runs_before)
        (self.state / "fail_rm").unlink()
        (self.state / "keep_marker").unlink()
        self.assertTrue(await self.supervisor.recover())
        self.assertEqual(self.supervisor.busy, 0)
        ok = await self.send(self.request("echo recovered"))
        self.assertEqual(ok["category"], "ok")

    async def test_recover_fails_closed_when_stale_list_fails(self):
        supervisor = await self.start()
        stale = self.stale_name("d" * 24)
        (self.state / "containers" / stale).write_text("x")
        (self.state / "fail_ps").write_text("1")
        self.assertFalse(await supervisor.recover())
        self.assertFalse(supervisor.healthy)
        self.assertTrue((self.state / "containers" / stale).exists())

    async def test_recover_sweeps_untracked_stale_container_before_healthy(self):
        supervisor = await self.start()
        stale = self.stale_name("e" * 24)
        (self.state / "containers" / stale).write_text("x")
        self.assertTrue(await supervisor.recover())
        self.assertFalse((self.state / "containers" / stale).exists())
        self.assertTrue(supervisor.healthy)

    async def test_daemon_disconnect_during_cleanup_holds_slot_and_orphan(self):
        supervisor = await self.start(reaper_interval_secs=5.0)
        response = await self.send(self.request("break_daemon"))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(supervisor.busy, 1)
        self.assertEqual(len(supervisor.orphans), 1)
        self.assertEqual(len(supervisor.slot_orphans), 1)
        self.assertFalse(supervisor.healthy)

    async def test_start_sweeps_stale_containers_from_previous_process(self):
        stale = self.stale_name("a" * 24)
        (self.state / "containers" / stale).write_text("x")
        supervisor = await self.start()
        self.assertFalse((self.state / "containers" / stale).exists())
        self.assertTrue(supervisor.healthy)
        self.assertTrue(any(call and call[0] == "ps" for call in self.calls()))

    async def test_background_reaper_removes_stale_container_without_requests(self):
        supervisor = await self.start(reaper_interval_secs=0.1)
        stale = self.stale_name("b" * 24)
        (self.state / "containers" / stale).write_text("x")
        await self.wait_until(lambda: not (self.state / "containers" / stale).exists())
        self.assertTrue(supervisor.healthy)

    async def test_background_reaper_recovers_failed_cleanup_without_requests(self):
        supervisor = await self.start(reaper_interval_secs=0.1)
        (self.state / "fail_rm").write_text("1")
        response = await self.send(self.request("echo first"))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(supervisor.busy, 1)
        self.assertFalse(supervisor.healthy)
        (self.state / "fail_rm").unlink()
        await self.wait_until(
            lambda: supervisor.busy == 0
            and supervisor.healthy
            and not list((self.state / "containers").iterdir())
        )
        after = await self.send(self.request("echo after"))
        self.assertEqual(after["category"], "ok")

    async def test_start_sweep_failure_stays_unhealthy_until_reaper_cleans(self):
        stale = self.stale_name("c" * 24)
        (self.state / "containers" / stale).write_text("x")
        (self.state / "fail_rm").write_text("1")
        supervisor = await self.start(reaper_interval_secs=0.1)
        self.assertTrue((self.state / "containers" / stale).exists())
        self.assertFalse(supervisor.healthy)
        self.assertIn(stale, supervisor.orphans)
        self.assertEqual(supervisor.busy, 0)
        (self.state / "fail_rm").unlink()
        await self.wait_until(
            lambda: supervisor.healthy
            and not supervisor.orphans
            and not (self.state / "containers" / stale).exists()
        )
        self.assertEqual(supervisor.busy, 0)

    async def test_probe_accepts_plain_image_id_digest(self):
        supervisor = await self.start(image="sha256:" + "b" * 64)
        self.assertTrue(supervisor.healthy)
        response = await self.send(self.request("echo ok"))
        self.assertEqual(response["category"], "ok")

    async def test_probe_rejects_wrong_image_digest(self):
        (self.state / "wrong_digest").write_text("1")
        supervisor = await self.start()
        self.assertFalse(supervisor.healthy)
        response = await self.send(self.request("echo blocked"))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.run_calls(), [])

    async def test_probe_handles_large_runtimes_metadata_before_runsc(self):
        supervisor = await self.start()
        self.assertTrue(supervisor.healthy)
        response = await self.send(self.request("echo ok"))
        self.assertEqual(response["category"], "ok")

    async def test_probe_failure_disables_execution_and_recovers(self):
        (self.state / "no_runsc").write_text("1")
        await self.start(recovery_interval_secs=1.0)
        self.assertFalse(self.supervisor.healthy)
        response = await self.send(self.request("echo blocked"))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.run_calls(), [])
        (self.state / "no_runsc").unlink()
        self.assertTrue(await self.supervisor.probe())
        await self.supervisor.recover()
        ok = await self.send(self.request("echo enabled"))
        self.assertEqual(ok["category"], "ok")

    async def test_global_slots_reject_third_concurrent_call(self):
        await self.start(max_slots=2, wall_deadline_secs=3.0)
        first = asyncio.create_task(self.send(self.request("sleep_short", request_id="one"), timeout=4.0))
        second = asyncio.create_task(self.send(self.request("sleep_short", request_id="two"), timeout=4.0))
        await asyncio.sleep(0.15)
        third = await self.send(self.request("echo third", request_id="three"))
        self.assertEqual(third["category"], "rate_limited")
        results = await asyncio.gather(first, second)
        self.assertEqual([r["category"] for r in results], ["ok", "ok"])
        self.assertEqual(self.supervisor.busy, 0)
        after = await self.send(self.request("echo after", request_id="after"))
        self.assertEqual(after["category"], "ok")

    async def test_each_call_uses_a_new_container_name(self):
        await self.start()
        await self.send(self.request("echo one", request_id="one"))
        await self.send(self.request("echo two", request_id="two"))
        names = [call[call.index("--name") + 1] for call in self.run_calls()]
        self.assertEqual(len(names), 2)
        self.assertNotEqual(names[0], names[1])
        self.assertTrue(all(name.startswith("maksut-python-") for name in names))

    async def test_code_and_output_do_not_appear_in_supervisor_logs(self):
        await self.start()
        import contextlib
        import io

        captured = io.StringIO()
        with contextlib.redirect_stderr(captured):
            response = await self.send(self.request("echo SECRET_MARKER_123"))
        self.assertEqual(response["category"], "ok")
        self.assertNotIn("SECRET_MARKER_123", captured.getvalue())


if __name__ == "__main__":
    unittest.main()
