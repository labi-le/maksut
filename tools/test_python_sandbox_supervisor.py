import asyncio
import base64
import importlib.util
import ipaddress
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
import base64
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
    if "emit_artifact" in code:
        finish(name, 0)
        if "bad_name" in code:
            payloads = [("../evil.png", b"pngbytes")]
        elif "many" in code:
            payloads = [(f"f{index}.txt", b"x") for index in range(4)]
        else:
            payloads = [
                ("plot.png", b"\x89PNG\r\n\x1a\n"),
                ("data.csv", b"a,b\n1,2\n"),
            ]
        document = {
            "files": [
                {
                    "name": artifact_name,
                    "data_b64": base64.b64encode(data).decode("ascii"),
                }
                for artifact_name, data in payloads
            ]
        }
        encoded = json.dumps(document, ensure_ascii=True, separators=(",", ":"))
        print("before-marker", flush=True)
        sys.stdout.buffer.write(
            b"\n__MAKSUT_ARTIFACTS_V1__:" + encoded.encode("ascii") + b"\n"
        )
        sys.stdout.buffer.flush()
        return 0
    if "bigout_artifact" in code:
        finish(name, 0)
        try:
            sys.stdout.buffer.write(b"x" * (1024 * 1024))
            sys.stdout.buffer.flush()
            document = {
                "files": [
                    {
                        "name": "plot.png",
                        "data_b64": base64.b64encode(b"png").decode("ascii"),
                    }
                ]
            }
            encoded = json.dumps(document, ensure_ascii=True, separators=(",", ":"))
            sys.stdout.buffer.write(
                b"\n__MAKSUT_ARTIFACTS_V1__:" + encoded.encode("ascii") + b"\n"
            )
            sys.stdout.buffer.flush()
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

FAKE_NFT = r'''#!/usr/bin/env -S python3 -S
import json
import os
import re
import shlex
import sys

STATE_DIR = __STATE_DIR__
LOG = STATE_DIR + "/calls.jsonl"
STATE_FILE = STATE_DIR + "/state.json"
DEMO_ENTRIES = {"nftables": []}


def record():
    with open(LOG, "a") as handle:
        handle.write(json.dumps(sys.argv[1:]) + "\n")


def load_entries():
    if not os.path.exists(STATE_FILE):
        return []
    with open(STATE_FILE) as handle:
        document = json.load(handle)
    if not isinstance(document, dict) or not isinstance(document.get("nftables"), list):
        raise ValueError("malformed state")
    return list(document["nftables"])


def save_entries(entries):
    with open(STATE_FILE, "w") as handle:
        json.dump({"nftables": entries}, handle)


def next_handle(entries):
    handles = [
        value.get("handle", 0)
        for entry in entries
        for value in entry.values()
        if isinstance(value, dict) and isinstance(value.get("handle"), int)
    ]
    return max(handles, default=0) + 1


def table_entries(entries, name):
    return [
        entry
        for entry in entries
        if (
            "table" in entry
            and entry["table"].get("name") == name
        )
        or (
            any(key in entry for key in ("chain", "rule"))
            and next(iter(entry.values())).get("table") == name
        )
    ]


def remove_table(entries, name):
    return [entry for entry in entries if entry not in table_entries(entries, name)]


def build_expr(tokens):
    expr = []

    def match(left, right):
        expr.append({"match": {"op": "==", "left": left, "right": right}})

    index = 0
    while index < len(tokens):
        token = tokens[index]
        if token in ("iifname", "oifname"):
            if index + 1 >= len(tokens):
                raise ValueError("missing interface")
            match({"meta": {"key": token}}, tokens[index + 1])
            index += 2
        elif token == "ip" and index + 2 < len(tokens) and tokens[index + 1] == "daddr":
            match(
                {"payload": {"protocol": "ip", "field": "daddr"}},
                tokens[index + 2],
            )
            index += 3
        elif token == "ip" and index + 2 < len(tokens) and tokens[index + 1] == "protocol":
            match(
                {"payload": {"protocol": "ip", "field": "protocol"}},
                tokens[index + 2],
            )
            index += 3
        elif token in ("tcp", "udp") and index + 2 < len(tokens) and tokens[index + 1] == "dport":
            if not tokens[index + 2].isdigit():
                raise ValueError("bad dport")
            match(
                {"payload": {"protocol": token, "field": "dport"}},
                int(tokens[index + 2]),
            )
            index += 3
        elif token in ("accept", "drop"):
            expr.append({token: None})
            index += 1
        else:
            raise ValueError("unsupported token " + token)
    return expr


def parse_script(script, entries):
    lines = [line.strip() for line in script.splitlines() if line.strip()]
    index = 0

    def parse_table(i):
        match = re.fullmatch(r"table inet ([a-z][a-z0-9_]*) \{", lines[i])
        if not match:
            raise ValueError("bad table line")
        table_name = match.group(1)
        if table_entries(entries, table_name):
            raise ValueError("table already exists")
        table_handle = next_handle(entries)
        entries.append(
            {"table": {"family": "inet", "name": table_name, "handle": table_handle}}
        )
        i += 1
        while lines[i] != "}":
            match = re.fullmatch(r"chain ([a-z][a-z0-9_]*) \{", lines[i])
            if not match:
                raise ValueError("bad chain line")
            chain_name = match.group(1)
            decl = re.fullmatch(
                r"type filter hook (forward|input) priority 0; policy accept;",
                lines[i + 1],
            )
            if not decl or decl.group(1) != chain_name:
                raise ValueError("bad chain declaration")
            chain_handle = next_handle(entries)
            entries.append(
                {
                    "chain": {
                        "family": "inet",
                        "table": table_name,
                        "name": chain_name,
                        "handle": chain_handle,
                        "type": "filter",
                        "hook": decl.group(1),
                        "prio": 0,
                        "policy": "accept",
                    }
                }
            )
            i += 2
            while lines[i] != "}":
                tokens = shlex.split(lines[i])
                expr = build_expr(tokens)
                entries.append(
                    {
                        "rule": {
                            "family": "inet",
                            "table": table_name,
                            "chain": chain_name,
                            "handle": next_handle(entries),
                            "expr": expr,
                        }
                    }
                )
                i += 1
            i += 1
        return i + 1

    while index < len(lines):
        line = lines[index]
        if line.startswith("delete table "):
            parts = line.split()
            if len(parts) != 4 or parts[:3] != ["delete", "table", "inet"]:
                raise ValueError("bad delete line")
            entries[:] = remove_table(entries, parts[3])
            index += 1
            continue
        index = parse_table(index)
    return entries


def main():
    record()
    args = sys.argv[1:]
    state_dir = STATE_DIR
    if os.path.exists(state_dir + "/fail"):
        print("nft: simulated failure", file=sys.stderr)
        return 1
    if args == ["-f", "-"]:
        if os.path.exists(state_dir + "/fail_apply"):
            print("Error: simulated transaction failure", file=sys.stderr)
            return 1
        script = sys.stdin.read()
        with open(state_dir + "/applies.txt", "a") as handle:
            handle.write(json.dumps(script) + "\n")
        try:
            entries = load_entries()
            save_entries(parse_script(script, entries))
        except Exception as error:
            print(f"Error: {error}", file=sys.stderr)
            return 1
        return 0
    if (
        len(args) == 5
        and args[0] in ("--json", "-j")
        and args[1:4] == ["list", "table", "inet"]
    ):
        if os.path.exists(state_dir + "/malformed"):
            print("{not-json", flush=True)
            return 0
        try:
            entries = load_entries()
        except Exception as error:
            print(f"Error: {error}", file=sys.stderr)
            return 1
        name = args[4]
        selected = table_entries(entries, name)
        if not selected:
            print("Error: Could not process rule: No such file or directory", file=sys.stderr)
            return 1
        document = {
            "nftables": [
                {"metainfo": {"version": "1.0.9", "json_schema_version": 1}},
                *selected,
            ]
        }
        print(json.dumps(document), flush=True)
        return 0
    print("nft: unsupported invocation", file=sys.stderr)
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
        self.nft_dir = self.state / "nft"
        self.nft_dir.mkdir(parents=True)
        self.nft = self.root / "nft"
        self.nft.write_text(
            FAKE_NFT.replace("__STATE_DIR__", json.dumps(str(self.nft_dir)))
        )
        self.nft.chmod(0o755)
        self.log = self.state / "calls.jsonl"
        self.supervisor = None
        self.config = None
        for patch in (
            mock.patch.object(network_module, "_host_route_conflicts", return_value=False),
            mock.patch.object(
                network_module, "discover_local_public_ips", return_value=()
            ),
        ):
            patch.start()
            self.addCleanup(patch.stop)

    async def asyncTearDown(self):
        if self.supervisor is not None:
            await self.supervisor.close()
        self.tmp.cleanup()

    async def start(self, **overrides):
        if overrides.get("public_egress") and "host_public_ips" not in overrides:
            overrides["host_public_ips"] = ("93.100.194.40",)
        config = supervisor_module.Config(
            socket_path=self.root / "sandbox.sock",
            docker_bin=str(self.fake),
            image=overrides.pop(
                "image", "maksut-python-sandbox@sha256:" + "a" * 64
            ),
            wall_deadline_secs=overrides.pop("wall_deadline_secs", 2.0),
            recovery_interval_secs=overrides.pop("recovery_interval_secs", 1.0),
            probe_timeout_secs=overrides.pop("probe_timeout_secs", 10.0),
            nft_bin=str(self.nft),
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

    def nft_calls(self):
        log = self.nft_dir / "calls.jsonl"
        if not log.exists():
            return []
        return [json.loads(line) for line in log.read_text().splitlines() if line]

    def nft_applies(self):
        return [call for call in self.nft_calls() if call == ["-f", "-"]]

    def nft_apply_scripts(self):
        path = self.nft_dir / "applies.txt"
        if not path.exists():
            return []
        return [json.loads(line) for line in path.read_text().splitlines() if line]

    def nft_state(self):
        state_file = self.nft_dir / "state.json"
        if not state_file.exists():
            return {"nftables": []}
        return json.loads(state_file.read_text())

    def set_nft_state(self, state):
        (self.nft_dir / "state.json").write_text(json.dumps(state))

    def installed_nft_policy(self):
        firewall_module = sys.modules["python_sandbox_firewall"]
        return firewall_module.parse_policy_json(
            json.dumps(self.nft_state()).encode("utf-8")
        )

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
        with self.assertRaises(ValueError):
            supervisor_module.Config(
                public_egress=True, **base
            ).validate()
        with self.assertRaises(ValueError):
            supervisor_module.Config(
                public_egress=True, host_public_ips=(), **base
            ).validate()
        argv = ["--socket", "/tmp/sock", "--image", "sha256:" + "a" * 64]
        with mock.patch.dict(
            os.environ,
            {"MAKSUT_SANDBOX_HOST_PUBLIC_IPS": ""},
        ):
            with self.assertRaises(ValueError):
                supervisor_module.Config.from_args(
                    [*argv, "--public-egress"]
                )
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
        with self.assertRaises(ValueError):
            supervisor_module.Config(nft_bin="   ", **base).validate()
        parsed = supervisor_module.Config.from_args(
            [*argv, "--nft-bin", "/run/current-system/sw/bin/nft"]
        )
        self.assertEqual(parsed.nft_bin, "/run/current-system/sw/bin/nft")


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
        self.assertIn("/opt/maksut/runner.py", call)
        self.assertNotIn("artifacts", response)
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
        self.assertEqual(self.nft_calls(), [])
        self.assertFalse(self.config.resolv_conf_path.exists())
        run = self.run_calls()[0]
        self.assertIn("--network=none", run)
        self.assertNotIn(f"--network={policy_module.EGRESS_NETWORK}", run)
        self.assertFalse(any(str(arg).startswith("--dns=") for arg in run))
        self.assertNotIn("--mount", run)
        self.assertFalse(
            any(str(arg).startswith("type=") for arg in run)
        )

    async def test_public_request_refused_when_config_off(self):
        supervisor = await self.start()
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertFalse(supervisor.healthy)
        self.assertEqual(self.run_calls(), [])
        self.assertEqual(self.network_calls(), [])
        self.assertEqual(self.nft_calls(), [])

    async def test_public_egress_mounts_only_resolv_conf_read_only(self):
        await self.start(public_egress=True)
        response = await self.send(
            self.request("echo mount-check", public_egress=True)
        )
        self.assertEqual(response["category"], "ok")
        run = self.run_calls()[0]
        mounts = [
            run[index + 1]
            for index, arg in enumerate(run)
            if arg == "--mount"
        ]
        self.assertEqual(
            mounts,
            [
                (
                    f"type=bind,source={self.config.resolv_conf_path},"
                    "target=/etc/resolv.conf,readonly=true"
                )
            ],
        )
        self.assertFalse(
            any(
                arg in ("-v", "--volume")
                or str(arg).startswith("--volume=")
                or str(arg).startswith("--mount=")
                for arg in run
            )
        )

    async def test_public_egress_sets_up_network_and_nft_table_before_healthy(self):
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

        installed = self.installed_nft_policy()
        self.assertIsNotNone(installed)
        expected_scope = policy_module.normalize_scope(
            policy_module.EgressScope(host_public_ips=("93.100.194.40",))
        )
        self.assertEqual(installed, policy_module.nft_policy(expected_scope))
        state = self.nft_state()
        self.assertEqual(
            len([entry for entry in state["nftables"] if "table" in entry]), 1
        )
        self.assertEqual(
            sorted(
                entry["chain"]["name"]
                for entry in state["nftables"]
                if "chain" in entry
            ),
            ["forward", "input"],
        )
        self.assertEqual(len(self.nft_applies()), 1)
        script = self.nft_apply_scripts()[0]
        self.assertTrue(script.startswith(f"table inet {policy_module.NFT_TABLE} {{"))
        self.assertIn("type filter hook forward priority 0; policy accept;", script)
        self.assertIn("type filter hook input priority 0; policy accept;", script)

        response = await self.send(self.request("echo egress", public_egress=True))
        self.assertEqual(response["category"], "ok")
        resolv_path = self.config.resolv_conf_path
        self.assertEqual(resolv_path, self.root / "resolv.conf")
        self.assertEqual(
            resolv_path.read_bytes(),
            b"nameserver 192.168.1.1\noptions edns0 trust-ad\n",
        )
        self.assertEqual(resolv_path.stat().st_mode & 0o777, 0o444)
        run = self.run_calls()[0]
        self.assertIn(f"--network={policy_module.EGRESS_NETWORK}", run)
        self.assertNotIn("--network=none", run)
        self.assertFalse(any(str(arg).startswith("--dns=") for arg in run))
        expected_mount = (
            f"type=bind,source={resolv_path},"
            "target=/etc/resolv.conf,readonly=true"
        )
        self.assertEqual(
            [run[index + 1] for index, arg in enumerate(run) if arg == "--mount"],
            [expected_mount],
        )
        self.assertFalse(any(arg in ("-v", "--volume") for arg in run))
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
        self.assertNotIn("--mount", none_run)
        self.assertEqual(
            [arg for arg in none_run if arg in ("-v", "--volume")],
            [],
        )

    async def test_public_egress_resolv_conf_drift_fails_closed_and_repairs(self):
        supervisor = await self.start(public_egress=True)
        self.assertTrue(supervisor.healthy)
        resolv_path = self.config.resolv_conf_path
        resolv_path.chmod(0o644)
        resolv_path.write_text("nameserver 1.1.1.1\nsearch lan\n")
        response = await self.send(
            self.request("echo blocked", public_egress=True)
        )
        self.assertEqual(response["category"], "unhealthy")
        self.assertFalse(supervisor.healthy)
        self.assertEqual(self.run_calls(), [])
        self.assertTrue(await supervisor.recover(timeout=2.0))
        self.assertTrue(supervisor.healthy)
        self.assertEqual(
            resolv_path.read_bytes(),
            b"nameserver 192.168.1.1\noptions edns0 trust-ad\n",
        )
        self.assertEqual(resolv_path.stat().st_mode & 0o777, 0o444)
        response = await self.send(
            self.request("echo repaired", public_egress=True)
        )
        self.assertEqual(response["category"], "ok")

    async def test_public_egress_restart_is_idempotent(self):
        await self.start(public_egress=True)
        self.assertTrue(self.supervisor.healthy)
        response = await self.send(self.request("echo first", public_egress=True))
        self.assertEqual(response["category"], "ok")
        network_before = (
            self.state / "networks" / f"{policy_module.EGRESS_NETWORK}.json"
        ).read_text()
        nft_before = self.nft_state()
        applies_before = len(self.nft_applies())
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
        self.assertEqual(self.nft_state(), nft_before)
        self.assertEqual(len(self.nft_applies()), applies_before)
        self.assertEqual(
            len([call for call in self.network_calls() if call[1] == "create"]),
            creates_before,
        )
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
        self.assertEqual(self.nft_calls(), [])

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
        self.assertEqual(self.nft_calls(), [])

    async def test_public_egress_firewall_failure_fails_closed(self):
        (self.nft_dir / "fail").write_text("1")
        supervisor = await self.start(public_egress=True)
        self.assertFalse(supervisor.healthy)
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.run_calls(), [])
        self.assertEqual(self.nft_applies(), [])
        self.assertIsNone(self.installed_nft_policy())

    async def test_public_egress_nft_apply_failure_fails_closed(self):
        (self.nft_dir / "fail_apply").write_text("1")
        supervisor = await self.start(public_egress=True)
        self.assertFalse(supervisor.healthy)
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.run_calls(), [])
        self.assertEqual(len(self.nft_applies()), 1)
        self.assertIsNone(self.installed_nft_policy())

    async def test_public_egress_nft_malformed_json_fails_closed(self):
        (self.nft_dir / "malformed").write_text("1")
        supervisor = await self.start(public_egress=True)
        self.assertFalse(supervisor.healthy)
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.run_calls(), [])
        self.assertEqual(self.nft_applies(), [])
        (self.nft_dir / "malformed").unlink()
        await self.supervisor.close()
        self.supervisor = None
        supervisor = await self.start(public_egress=True)
        self.assertTrue(supervisor.healthy)
        (self.nft_dir / "malformed").write_text("1")
        response = await self.send(self.request("echo blocked again", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertFalse(supervisor.healthy)
        self.assertEqual(self.run_calls(), [])

    async def test_public_egress_network_create_failure_fails_closed(self):
        (self.state / "fail_network_create").write_text("1")
        supervisor = await self.start(public_egress=True)
        self.assertFalse(supervisor.healthy)
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertEqual(self.run_calls(), [])
        self.assertEqual(self.nft_calls(), [])

    async def test_atomic_nft_create_sweeps_stale_and_replace_is_one_batch(self):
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
        self.assertEqual(len(self.nft_applies()), 1)
        create_script = self.nft_apply_scripts()[0]
        self.assertFalse(create_script.startswith("delete table"))
        self.assertIn(f"chain {policy_module.NFT_FORWARD_CHAIN} {{", create_script)
        self.assertIn(f"chain {policy_module.NFT_INPUT_CHAIN} {{", create_script)
        expected_scope = policy_module.normalize_scope(
            policy_module.EgressScope(host_public_ips=("93.100.194.40",))
        )
        self.assertEqual(
            self.installed_nft_policy(), policy_module.nft_policy(expected_scope)
        )

        await self.supervisor.close()
        self.supervisor = None
        drifted = self.nft_state()
        drifted["nftables"] = [
            entry
            for entry in drifted["nftables"]
            if not (
                "chain" in entry
                and entry["chain"].get("name") == policy_module.NFT_INPUT_CHAIN
            )
            and not (
                "rule" in entry
                and entry["rule"].get("chain") == policy_module.NFT_INPUT_CHAIN
            )
        ]
        self.set_nft_state(drifted)
        (self.nft_dir / "calls.jsonl").unlink()
        (self.nft_dir / "applies.txt").unlink()
        supervisor = await self.start(public_egress=True)
        self.assertTrue(supervisor.healthy)
        self.assertEqual(len(self.nft_applies()), 1)
        replace_script = self.nft_apply_scripts()[0]
        self.assertTrue(
            replace_script.startswith(f"delete table inet {policy_module.NFT_TABLE}\n")
        )
        self.assertIn(f"chain {policy_module.NFT_FORWARD_CHAIN} {{", replace_script)
        self.assertIn(f"chain {policy_module.NFT_INPUT_CHAIN} {{", replace_script)
        expected_scope = policy_module.normalize_scope(
            policy_module.EgressScope(host_public_ips=("93.100.194.40",))
        )
        self.assertEqual(
            self.installed_nft_policy(), policy_module.nft_policy(expected_scope)
        )

    async def test_host_public_ip_is_dropped_before_public_allow(self):
        host_ip = "93.100.194.40"
        supervisor = await self.start(
            public_egress=True, host_public_ips=(host_ip,)
        )
        self.assertTrue(supervisor.healthy)
        installed = self.installed_nft_policy()
        self.assertIsNotNone(installed)
        forward = installed.forward
        drop = policy_module.NftRule(
            iifname=policy_module.EGRESS_BRIDGE,
            verdict="drop",
            ip_daddr=ipaddress.IPv4Network(f"{host_ip}/32"),
        )
        allow = policy_module.NftRule(
            iifname=policy_module.EGRESS_BRIDGE,
            verdict="accept",
            l4proto="tcp",
        )
        self.assertIn(drop, forward)
        self.assertIn(allow, forward)
        self.assertLess(forward.index(drop), forward.index(allow))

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
        installed = self.installed_nft_policy()
        self.assertIsNotNone(installed)
        self.assertEqual(installed, policy_module.nft_policy(scope))
        forward = installed.forward
        drop = policy_module.NftRule(
            iifname=policy_module.EGRESS_BRIDGE,
            verdict="drop",
            ip_daddr=ipaddress.IPv4Network("93.184.216.0/24"),
        )
        interface = policy_module.NftRule(
            iifname=policy_module.EGRESS_BRIDGE,
            verdict="drop",
            oifname="br-pubnet",
        )
        allow = policy_module.NftRule(
            iifname=policy_module.EGRESS_BRIDGE,
            verdict="accept",
            l4proto="tcp",
        )
        self.assertIn(drop, forward)
        self.assertIn(interface, forward)
        self.assertLess(forward.index(drop), forward.index(allow))
        self.assertLess(forward.index(interface), forward.index(allow))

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
        self.assertEqual(self.installed_nft_policy(), policy_module.nft_policy(scope))

    async def test_concurrent_ensure_egress_mutations_are_serialized(self):
        host_public_ips = ("93.100.194.40",)
        results = await asyncio.gather(
            *(
                asyncio.to_thread(
                    network_module.ensure_egress,
                    str(self.fake),
                    str(self.nft),
                    10.0,
                    host_public_ips,
                )
                for _ in range(4)
            )
        )
        self.assertTrue(all(results), results)
        scope = policy_module.normalize_scope(
            policy_module.EgressScope(host_public_ips=host_public_ips)
        )
        self.assertEqual(
            self.installed_nft_policy(), policy_module.nft_policy(scope)
        )
        state = self.nft_state()
        self.assertEqual(
            len([entry for entry in state["nftables"] if "table" in entry]), 1
        )
        self.assertEqual(
            sorted(
                entry["chain"]["name"]
                for entry in state["nftables"]
                if "chain" in entry
            ),
            ["forward", "input"],
        )
        self.assertTrue(
            network_module.verify_egress(
                str(self.fake),
                str(self.nft),
                5.0,
                host_public_ips,
            )
        )

    async def test_public_egress_policy_drift_refuses_and_recovers(self):
        supervisor = await self.start(public_egress=True)
        self.assertTrue(supervisor.healthy)
        drifted = self.nft_state()
        dropped = False
        kept = []
        for entry in drifted["nftables"]:
            if (
                not dropped
                and "rule" in entry
                and entry["rule"].get("chain") == policy_module.NFT_FORWARD_CHAIN
            ):
                dropped = True
                continue
            kept.append(entry)
        self.assertTrue(dropped)
        drifted["nftables"] = kept
        self.set_nft_state(drifted)
        response = await self.send(self.request("echo blocked", public_egress=True))
        self.assertEqual(response["category"], "unhealthy")
        self.assertFalse(supervisor.healthy)
        self.assertEqual(self.run_calls(), [])
        self.assertTrue(await supervisor.recover(timeout=10.0))
        self.assertTrue(supervisor.healthy)
        restored = await self.send(self.request("echo restored", public_egress=True))
        self.assertEqual(restored["category"], "ok")
        expected_scope = policy_module.normalize_scope(
            policy_module.EgressScope(host_public_ips=("93.100.194.40",))
        )
        self.assertEqual(
            self.installed_nft_policy(), policy_module.nft_policy(expected_scope)
        )


class SchedulingTests(SupervisorHarness):
    async def test_public_preflight_does_not_hold_slot_lock_and_busy_checked_first(self):
        supervisor = await self.start(
            public_egress=True, max_slots=1, wall_deadline_secs=3.0
        )
        entered = asyncio.Event()
        release = asyncio.Event()
        calls = 0

        async def slow_verify(timeout=None):
            nonlocal calls
            calls += 1
            entered.set()
            await release.wait()
            return True

        supervisor._verify_egress = slow_verify
        worker = asyncio.create_task(
            self.send(
                self.request("echo first", public_egress=True, request_id="first"),
                timeout=4.0,
            )
        )
        await asyncio.wait_for(entered.wait(), timeout=1.0)
        self.assertFalse(supervisor.slot_lock.locked())
        await asyncio.wait_for(supervisor.slot_lock.acquire(), timeout=0.2)
        supervisor.slot_lock.release()
        release.set()
        first = await worker
        self.assertEqual(first["category"], "ok")

        supervisor._verify_egress = slow_verify
        release.clear()
        entered.clear()
        # Re-check busy before preflight: with a running slot, no verification call.
        supervisor.busy = 1
        calls = 0
        second = await self.send(
            self.request("echo second", public_egress=True, request_id="second"),
            timeout=2.0,
        )
        self.assertEqual(second["category"], "rate_limited")
        self.assertEqual(calls, 0)
        supervisor.busy = 0

    async def test_lock_wait_and_slow_preflight_are_inside_call_deadline(self):
        supervisor = await self.start(
            public_egress=True, wall_deadline_secs=1.0
        )
        await asyncio.wait_for(supervisor.slot_lock.acquire(), timeout=0.2)
        started = time.monotonic()
        response = await self.send(
            self.request("echo locked", public_egress=True, request_id="locked"),
            timeout=3.0,
        )
        elapsed = time.monotonic() - started
        supervisor.slot_lock.release()
        self.assertEqual(response["category"], "unhealthy")
        self.assertLess(elapsed, 2.0)
        self.assertEqual(self.run_calls(), [])

        async def forever_verify(timeout=None):
            await asyncio.sleep(30)
            return True

        supervisor._verify_egress = forever_verify
        started = time.monotonic()
        response = await self.send(
            self.request("echo slow", public_egress=True, request_id="slow"),
            timeout=3.0,
        )
        elapsed = time.monotonic() - started
        self.assertEqual(response["category"], "unhealthy")
        self.assertLess(elapsed, 2.0)
        self.assertEqual(self.run_calls(), [])

    async def test_preflight_and_execution_share_call_deadline(self):
        supervisor = await self.start(
            public_egress=True, wall_deadline_secs=1.0
        )

        async def slow_verify(timeout=None):
            await asyncio.sleep(0.55)
            return True

        supervisor._verify_egress = slow_verify
        started = time.monotonic()
        response = await self.send(
            self.request("sleep_long", public_egress=True, request_id="shared"),
            timeout=3.0,
        )
        elapsed = time.monotonic() - started
        self.assertEqual(response["category"], "timeout")
        self.assertLess(elapsed, 1.8)
        self.assertEqual(supervisor.busy, 0)
        self.assertEqual(supervisor.orphans, set())

    async def test_startup_and_recover_order_one_guard_no_duplicate_ensure(self):
        config = supervisor_module.Config(
            socket_path=self.root / "schedule.sock",
            docker_bin=str(self.fake),
            image="maksut-python-sandbox@sha256:" + "a" * 64,
            wall_deadline_secs=2.0,
            probe_timeout_secs=2.0,
            public_egress=True,
            host_public_ips=("93.100.194.40",),
            nft_bin=str(self.nft),
        )
        supervisor = supervisor_module.Supervisor(config)
        self.config = config
        self.supervisor = supervisor
        events: list[str] = []

        async def ensure(timeout=None):
            events.append("ensure")
            return True

        async def sweep(timeout=None):
            events.append("sweep")
            return True

        async def probe_runtime(timeout):
            events.append("probe")
            return True

        supervisor._ensure_egress = ensure
        supervisor.sweep_orphans = sweep
        supervisor._probe_runtime = probe_runtime
        await supervisor.start()
        self.assertEqual(events, ["ensure", "sweep", "probe"])
        self.assertTrue(supervisor.healthy)
        events.clear()
        self.assertTrue(await supervisor.recover(timeout=1.0))
        self.assertEqual(events, ["ensure", "sweep", "probe"])
        self.assertTrue(supervisor.healthy)

    async def test_recover_single_deadline_aborts_slow_guard(self):
        config = supervisor_module.Config(
            socket_path=self.root / "deadline.sock",
            docker_bin=str(self.fake),
            image="maksut-python-sandbox@sha256:" + "a" * 64,
            wall_deadline_secs=2.0,
            probe_timeout_secs=2.0,
            public_egress=True,
            host_public_ips=("93.100.194.40",),
            nft_bin=str(self.nft),
        )
        supervisor = supervisor_module.Supervisor(config)
        self.config = config
        self.supervisor = supervisor
        events: list[str] = []

        async def slow_ensure(timeout=None):
            events.append("ensure")
            await asyncio.sleep(5.0)
            return True

        async def sweep(timeout=None):
            events.append("sweep")
            return True

        async def probe_runtime(timeout):
            events.append("probe")
            return True

        supervisor._ensure_egress = slow_ensure
        supervisor.sweep_orphans = sweep
        supervisor._probe_runtime = probe_runtime
        started = time.monotonic()
        self.assertFalse(await supervisor.recover(timeout=0.5))
        elapsed = time.monotonic() - started
        self.assertLess(elapsed, 1.2)
        self.assertEqual(events, ["ensure", "sweep"])
        self.assertFalse(supervisor.healthy)

    async def test_guard_failure_still_sweeps_stale_container(self):
        supervisor = await self.start(public_egress=True)
        self.assertTrue(supervisor.healthy)
        stale = self.stale_name("f" * 24)
        (self.state / "containers" / stale).write_text("x")

        async def guard_fail(timeout=None):
            return False

        supervisor._ensure_egress = guard_fail
        self.assertFalse(await supervisor.recover(timeout=2.0))
        self.assertFalse(supervisor.healthy)
        self.assertFalse((self.state / "containers" / stale).exists())

    async def test_slow_guard_cannot_starve_stale_sweep(self):
        supervisor = await self.start(public_egress=True)
        self.assertTrue(supervisor.healthy)
        stale = self.stale_name("9" * 24)
        (self.state / "containers" / stale).write_text("x")
        events: list[str] = []

        async def slow_guard(timeout=None):
            events.append("guard")
            await asyncio.sleep(5.0)
            return True

        supervisor._ensure_egress = slow_guard
        started = time.monotonic()
        self.assertFalse(await supervisor.recover(timeout=0.6))
        elapsed = time.monotonic() - started
        self.assertLess(elapsed, 1.2)
        self.assertFalse(supervisor.healthy)
        self.assertFalse((self.state / "containers" / stale).exists())

    async def test_start_guard_failure_still_sweeps_stale_container(self):
        config = supervisor_module.Config(
            socket_path=self.root / "startguard.sock",
            docker_bin=str(self.fake),
            image="maksut-python-sandbox@sha256:" + "a" * 64,
            wall_deadline_secs=2.0,
            probe_timeout_secs=2.0,
            public_egress=True,
            host_public_ips=("93.100.194.40",),
            nft_bin=str(self.nft),
        )
        stale = self.stale_name("8" * 24)
        (self.state / "containers" / stale).write_text("x")
        supervisor = supervisor_module.Supervisor(config)
        self.config = config
        self.supervisor = supervisor

        async def guard_fail(timeout=None):
            return False

        events: list[str] = []

        async def probe_runtime(timeout):
            events.append("probe")
            return True

        supervisor._ensure_egress = guard_fail
        supervisor._probe_runtime = probe_runtime
        await supervisor.start()
        self.assertFalse(supervisor.healthy)
        self.assertFalse((self.state / "containers" / stale).exists())
        self.assertEqual(events, [])

    async def test_start_slow_guard_cannot_starve_stale_sweep(self):
        config = supervisor_module.Config(
            socket_path=self.root / "startslow.sock",
            docker_bin=str(self.fake),
            image="maksut-python-sandbox@sha256:" + "a" * 64,
            wall_deadline_secs=2.0,
            probe_timeout_secs=0.6,
            public_egress=True,
            host_public_ips=("93.100.194.40",),
            nft_bin=str(self.nft),
        )
        stale = self.stale_name("7" * 24)
        (self.state / "containers" / stale).write_text("x")
        supervisor = supervisor_module.Supervisor(config)
        self.config = config
        self.supervisor = supervisor
        events: list[str] = []

        async def slow_guard(timeout=None):
            events.append("guard")
            await asyncio.sleep(5.0)
            return True

        async def probe_runtime(timeout):
            events.append("probe")
            return True

        supervisor._ensure_egress = slow_guard
        supervisor._probe_runtime = probe_runtime
        started = time.monotonic()
        await supervisor.start()
        elapsed = time.monotonic() - started
        self.assertLess(elapsed, 1.2)
        self.assertFalse(supervisor.healthy)
        self.assertFalse((self.state / "containers" / stale).exists())
        self.assertEqual(events, ["guard"])

    async def test_concurrent_recovery_waiter_does_not_redo_completed_recovery(self):
        config = supervisor_module.Config(
            socket_path=self.root / "concurrent.sock",
            docker_bin=str(self.fake),
            image="maksut-python-sandbox@sha256:" + "a" * 64,
            wall_deadline_secs=2.0,
            probe_timeout_secs=2.0,
            nft_bin=str(self.nft),
        )
        supervisor = supervisor_module.Supervisor(config)
        self.config = config
        self.supervisor = supervisor
        events: list[str] = []
        started = asyncio.Event()

        async def slow_sweep(timeout=None):
            events.append("sweep")
            started.set()
            await asyncio.sleep(0.15)
            return True

        async def probe_runtime(timeout):
            events.append("probe")
            return True

        supervisor.sweep_orphans = slow_sweep
        supervisor._probe_runtime = probe_runtime
        first = asyncio.create_task(supervisor.recover(timeout=2.0))
        await asyncio.wait_for(started.wait(), timeout=1.0)
        second = asyncio.create_task(supervisor.recover(timeout=2.0))
        await asyncio.sleep(0.02)
        self.assertTrue(await first)
        self.assertTrue(supervisor.healthy)
        last_probe = supervisor.last_probe
        self.assertTrue(await second)
        self.assertTrue(supervisor.healthy)
        self.assertEqual(supervisor.last_probe, last_probe)
        self.assertEqual(events, ["sweep", "probe"])
        self.assertTrue(await supervisor.recover(timeout=2.0))
        self.assertEqual(events, ["sweep", "probe", "sweep", "probe"])

    async def test_recovery_wait_timeout_does_not_clobber_active_recovery(self):
        config = supervisor_module.Config(
            socket_path=self.root / "waittimeout.sock",
            docker_bin=str(self.fake),
            image="maksut-python-sandbox@sha256:" + "a" * 64,
            wall_deadline_secs=2.0,
            probe_timeout_secs=2.0,
            nft_bin=str(self.nft),
        )
        supervisor = supervisor_module.Supervisor(config)
        self.config = config
        self.supervisor = supervisor
        supervisor.healthy = True
        events: list[str] = []
        started = asyncio.Event()

        async def slow_sweep(timeout=None):
            events.append("sweep")
            started.set()
            await asyncio.sleep(0.15)
            return True

        async def probe_runtime(timeout):
            events.append("probe")
            return True

        supervisor.sweep_orphans = slow_sweep
        supervisor._probe_runtime = probe_runtime
        first = asyncio.create_task(supervisor.recover(timeout=2.0))
        await asyncio.wait_for(started.wait(), timeout=1.0)
        last_probe = supervisor.last_probe
        self.assertFalse(await supervisor.recover(timeout=0.05))
        self.assertTrue(supervisor.healthy)
        self.assertEqual(supervisor.last_probe, last_probe)
        self.assertTrue(await first)
        self.assertTrue(supervisor.healthy)
        self.assertEqual(events, ["sweep", "probe"])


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


class ArtifactResponseTests(SupervisorHarness):
    async def test_valid_artifacts_are_returned_only_for_ok(self):
        await self.start()
        response = await self.send(self.request("emit_artifact"))
        self.assertEqual(response["category"], "ok")
        self.assertEqual(response["stdout"], "before-marker\n")
        self.assertNotIn("__MAKSUT_ARTIFACTS_V1__", response["stdout"])
        self.assertEqual(
            response["artifacts"],
            [
                {
                    "name": "plot.png",
                    "data_b64": base64.b64encode(b"\x89PNG\r\n\x1a\n").decode("ascii"),
                },
                {
                    "name": "data.csv",
                    "data_b64": base64.b64encode(b"a,b\n1,2\n").decode("ascii"),
                },
            ],
        )
        plain = await self.send(self.request("echo plain", request_id="plain"))
        self.assertEqual(plain["category"], "ok")
        self.assertNotIn("artifacts", plain)

    async def test_invalid_or_excess_artifacts_are_dropped(self):
        await self.start()
        bad_name = await self.send(self.request("emit_artifact_bad_name"))
        self.assertEqual(bad_name["category"], "ok")
        self.assertNotIn("artifacts", bad_name)
        many = await self.send(
            self.request("emit_artifact_many", request_id="many")
        )
        self.assertEqual(many["category"], "ok")
        self.assertNotIn("artifacts", many)

    async def test_stdout_limit_before_marker_wins_over_artifacts(self):
        await self.start(max_output_bytes=1024)
        response = await self.send(
            self.request("bigout_artifact"), timeout=4.0
        )
        self.assertEqual(response["category"], "output_limit")
        self.assertTrue(response["truncated"])
        self.assertNotIn("artifacts", response)

    async def test_default_deadline_and_response_timeout(self):
        self.assertEqual(
            runtime_module.PYTHON_COMMAND,
            ("python3", "-I", "-B", "/opt/maksut/runner.py"),
        )
        self.assertEqual(runtime_module.RESPONSE_WRITE_TIMEOUT_SECS, 5.0)
        config = supervisor_module.Config(
            socket_path=self.root / "defaults.sock",
            docker_bin=str(self.fake),
            image="maksut-python-sandbox@sha256:" + "a" * 64,
        )
        self.assertEqual(config.wall_deadline_secs, 20.0)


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
