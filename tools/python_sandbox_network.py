"""Bounded Docker network and public-egress setup for the Python sandbox.

The supervisor calls this only at startup, recovery and health verification;
Python requests never build or mutate network state. Any missing command,
malformed output, conflict, timeout or failing rule leaves the caller
unhealthy and refuses execution (fail closed).
"""
from __future__ import annotations

import ipaddress
import json
import re
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from python_sandbox_firewall import (
    EGRESS_MUTATION_LOCK,
    ensure_firewall,
    verify_firewall,
)
from python_sandbox_policy import (
    BRIDGE_NAME_RE,
    EGRESS_BRIDGE,
    EGRESS_GATEWAY,
    EGRESS_NETWORK,
    EGRESS_NETWORK_LABEL,
    EGRESS_SUBNET,
    MAX_DOCKER_NETWORKS,
    MAX_SCOPE_NETWORKS,
    NETWORK_NAME_RE,
    EgressScope,
    normalize_scope,
    validate_fixed_policy,
    validate_host_public_ips,
)
from python_sandbox_runtime import run_bounded
from python_sandbox_resolv import ensure_resolv_conf, verify_resolv_conf

NETWORK_LIST_CAP = 64 * 1024
NETWORK_INSPECT_CAP = 128 * 1024
CREATE_OUTPUT_CAP = 4096
LOCAL_ADDR_CAP = 64 * 1024
HOST_ROUTE_PATH = "/proc/net/route"
HOST_ROUTE_READ_CAP = 64 * 1024
MISSING_NETWORK_RE = re.compile(
    r"(?im)^\s*(?:error response from daemon:\s*)?no such network:\s*\S"
)
LOCAL_IPV4_RE = re.compile(r"\binet\s+(\d{1,3}(?:\.\d{1,3}){3})/")


@dataclass(frozen=True)
class NetworkInfo:
    """Validated subset of one `docker network inspect` document."""

    name: str
    id: str
    driver: str
    internal: bool
    labels: dict[str, str]
    options: dict[str, str]
    ipv4: tuple[ipaddress.IPv4Network, ...]
    ipv6: tuple[ipaddress.IPv6Network, ...]
    gateway: ipaddress.IPv4Address | None
    enable_ipv6: bool


def _parse_network_info(value: Any) -> NetworkInfo | None:
    if isinstance(value, list):
        if len(value) != 1:
            return None
        value = value[0]
    if not isinstance(value, dict):
        return None
    name = value.get("Name")
    network_id = value.get("Id", "")
    driver = value.get("Driver")
    if (
        not isinstance(name, str)
        or not isinstance(network_id, str)
        or not isinstance(driver, str)
    ):
        return None
    internal = value.get("Internal", False)
    enable_ipv6 = value.get("EnableIPv6", False)
    if not isinstance(internal, bool) or not isinstance(enable_ipv6, bool):
        return None
    labels = value.get("Labels")
    options = value.get("Options")
    if labels is None:
        labels = {}
    if options is None:
        options = {}
    if not isinstance(labels, dict) or not isinstance(options, dict):
        return None
    if not all(
        isinstance(key, str) and isinstance(item, str)
        for key, item in labels.items()
    ):
        return None
    if not all(
        isinstance(key, str) and isinstance(item, str)
        for key, item in options.items()
    ):
        return None
    ipam = value.get("IPAM")
    if ipam is None:
        ipam = {}
    if not isinstance(ipam, dict):
        return None
    configs = ipam.get("Config")
    if configs is None:
        configs = []
    if not isinstance(configs, list):
        return None
    ipv4: list[ipaddress.IPv4Network] = []
    ipv6: list[ipaddress.IPv6Network] = []
    gateway: ipaddress.IPv4Address | None = None
    for config in configs:
        if not isinstance(config, dict):
            return None
        subnet_raw = config.get("Subnet")
        gateway_raw = config.get("Gateway")
        if subnet_raw is None:
            if gateway_raw not in (None, ""):
                return None
            continue
        if not isinstance(subnet_raw, str):
            return None
        try:
            network = ipaddress.ip_network(subnet_raw, strict=False)
        except ValueError:
            return None
        if isinstance(network, ipaddress.IPv4Network):
            ipv4.append(network)
            if isinstance(gateway_raw, str) and gateway_raw:
                try:
                    gateway = ipaddress.IPv4Address(gateway_raw)
                except ipaddress.AddressValueError:
                    return None
        else:
            ipv6.append(network)
            if gateway_raw not in (None, ""):
                try:
                    ipaddress.IPv6Address(str(gateway_raw))
                except ipaddress.AddressValueError:
                    return None
    return NetworkInfo(
        name=name,
        id=network_id,
        driver=driver,
        internal=internal,
        labels=dict(labels),
        options=dict(options),
        ipv4=tuple(ipv4),
        ipv6=tuple(ipv6),
        gateway=gateway,
        enable_ipv6=enable_ipv6,
    )


def list_network_names(docker_bin: str, deadline: float) -> list[str] | None:
    result = run_bounded(
        docker_bin,
        ["network", "ls", "--format", "{{.Name}}"],
        deadline,
        NETWORK_LIST_CAP,
    )
    if result is None:
        return None
    code, output, _stderr = result
    if code != 0 or len(output) >= NETWORK_LIST_CAP:
        return None
    names: list[str] = []
    for line in output.decode("utf-8", errors="replace").splitlines():
        name = line.strip()
        if not name:
            continue
        if not NETWORK_NAME_RE.fullmatch(name):
            return None
        if name not in names:
            names.append(name)
        if len(names) > MAX_DOCKER_NETWORKS:
            return None
    return names


def inspect_network(
    docker_bin: str, name: str, deadline: float
) -> tuple[str, NetworkInfo | None]:
    if not NETWORK_NAME_RE.fullmatch(name):
        return "error", None
    result = run_bounded(
        docker_bin,
        ["network", "inspect", "--format", "{{json .}}", name],
        deadline,
        NETWORK_INSPECT_CAP,
    )
    if result is None:
        return "error", None
    code, output, stderr = result
    if code != 0:
        if MISSING_NETWORK_RE.search(stderr.decode("utf-8", errors="replace")):
            return "missing", None
        return "error", None
    if len(output) >= NETWORK_INSPECT_CAP:
        return "error", None
    try:
        raw = json.loads(output.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return "error", None
    info = _parse_network_info(raw)
    if info is None:
        return "error", None
    return "ok", info


def _verify_network_info(info: NetworkInfo) -> bool:
    subnet = ipaddress.IPv4Network(EGRESS_SUBNET, strict=True)
    gateway = ipaddress.IPv4Address(EGRESS_GATEWAY)
    return (
        info.name == EGRESS_NETWORK
        and info.driver == "bridge"
        and not info.internal
        and info.labels.get(EGRESS_NETWORK_LABEL) == "1"
        and info.options.get("com.docker.network.bridge.name") == EGRESS_BRIDGE
        and info.options.get("com.docker.network.bridge.enable_icc") == "false"
        and info.ipv4 == (subnet,)
        and info.gateway == gateway
        and not info.ipv6
        and not info.enable_ipv6
    )


def _proc_ip(hex_value: str) -> ipaddress.IPv4Address | None:
    try:
        raw = int(hex_value, 16)
    except ValueError:
        return None
    if not 0 <= raw <= 0xFFFF_FFFF:
        return None
    return ipaddress.IPv4Address(raw.to_bytes(4, "little"))


def _route_table_conflicts(
    data: bytes,
    expected_subnet: ipaddress.IPv4Network,
    ignore_interface: str | None = None,
) -> bool:
    if len(data) > HOST_ROUTE_READ_CAP:
        return True
    try:
        lines = data.decode("ascii").splitlines()
    except UnicodeDecodeError:
        return True
    if not lines or not lines[0].startswith("Iface"):
        return True
    for line in lines[1:]:
        columns = line.split()
        if not columns:
            continue
        if len(columns) < 8:
            return True
        if ignore_interface is not None and columns[0] == ignore_interface:
            continue
        destination = _proc_ip(columns[1])
        mask = _proc_ip(columns[7])
        if destination is None or mask is None:
            return True
        mask_int = int(mask)
        if mask_int == 0:
            continue
        prefix = mask_int.bit_count()
        if int(ipaddress.IPv4Network(f"0.0.0.0/{prefix}").netmask) != mask_int:
            return True
        network = ipaddress.IPv4Network(
            f"{ipaddress.IPv4Address(int(destination) & mask_int)}/{prefix}"
        )
        if network.overlaps(expected_subnet):
            return True
    return False


def _host_route_conflicts(
    expected_subnet: ipaddress.IPv4Network, ignore_interface: str | None = None
) -> bool:
    try:
        with open(HOST_ROUTE_PATH, "rb") as handle:
            data = handle.read(HOST_ROUTE_READ_CAP + 1)
    except OSError:
        return True
    return _route_table_conflicts(data, expected_subnet, ignore_interface)


def _ensure_network(docker_bin: str, deadline: float) -> bool:
    names = list_network_names(docker_bin, deadline)
    if names is None:
        return False
    expected_subnet = ipaddress.IPv4Network(EGRESS_SUBNET, strict=True)
    found_ours = False
    for name in names:
        status, info = inspect_network(docker_bin, name, deadline)
        if status != "ok" or info is None:
            return False
        if name == EGRESS_NETWORK:
            if not _verify_network_info(info):
                return False
            found_ours = True
            continue
        if any(network.overlaps(expected_subnet) for network in info.ipv4):
            return False
        if info.options.get("com.docker.network.bridge.name") == EGRESS_BRIDGE:
            return False
    if _host_route_conflicts(
        expected_subnet, EGRESS_BRIDGE if found_ours else None
    ):
        return False
    if found_ours:
        return True
    created = run_bounded(
        docker_bin,
        [
            "network",
            "create",
            "--driver",
            "bridge",
            "--subnet",
            EGRESS_SUBNET,
            "--gateway",
            EGRESS_GATEWAY,
            "--ipv6=false",
            "--opt",
            f"com.docker.network.bridge.name={EGRESS_BRIDGE}",
            "--opt",
            "com.docker.network.bridge.enable_icc=false",
            "--label",
            f"{EGRESS_NETWORK_LABEL}=1",
            "--label",
            "maksut.python_sandbox=1",
            EGRESS_NETWORK,
        ],
        deadline,
        CREATE_OUTPUT_CAP,
    )
    if created is None or created[0] != 0:
        return False
    status, info = inspect_network(docker_bin, EGRESS_NETWORK, deadline)
    return status == "ok" and info is not None and _verify_network_info(info)


def _verify_network(docker_bin: str, deadline: float) -> bool:
    status, info = inspect_network(docker_bin, EGRESS_NETWORK, deadline)
    return status == "ok" and info is not None and _verify_network_info(info)


def ensure_network(docker_bin: str, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    with EGRESS_MUTATION_LOCK:
        try:
            validate_fixed_policy()
        except ValueError:
            return False
        if time.monotonic() >= deadline:
            return False
        return _ensure_network(docker_bin, deadline)


def discover_local_public_ips(deadline: float) -> tuple[str, ...]:
    """Best-effort discovery of public IPv4 addresses assigned to host links."""
    result = run_bounded(
        "ip", ["-4", "-o", "addr", "show"], deadline, LOCAL_ADDR_CAP
    )
    if result is None:
        return ()
    code, output, _stderr = result
    if code != 0 or len(output) >= LOCAL_ADDR_CAP:
        return ()
    try:
        text = output.decode("utf-8")
    except UnicodeDecodeError:
        return ()
    addresses: set[str] = set()
    for match in LOCAL_IPV4_RE.finditer(text):
        raw = match.group(1)
        try:
            validate_host_public_ips((raw,))
        except ValueError:
            continue
        addresses.add(raw)
        if len(addresses) > MAX_SCOPE_NETWORKS:
            return ()
    return tuple(sorted(addresses, key=ipaddress.IPv4Address))


def _network_bridge_interface(info: NetworkInfo) -> str | None:
    if info.driver != "bridge":
        return ""
    custom = info.options.get("com.docker.network.bridge.name")
    if custom is not None:
        return custom if BRIDGE_NAME_RE.fullmatch(custom) else None
    if info.name == "bridge":
        return "docker0"
    if re.fullmatch(r"[0-9a-f]{64}", info.id):
        return f"br-{info.id[:12]}"
    return None


def _collect_egress_scope(
    docker_bin: str, deadline: float, host_public_ips: tuple[str, ...]
) -> EgressScope | None:
    try:
        explicit_ips = validate_host_public_ips(host_public_ips)
    except ValueError:
        return None
    names = list_network_names(docker_bin, deadline)
    if names is None:
        return None
    cidrs: set[str] = set()
    interfaces: set[str] = set()
    for name in names:
        status, info = inspect_network(docker_bin, name, deadline)
        if status != "ok" or info is None:
            return None
        if name == EGRESS_NETWORK:
            if not _verify_network_info(info):
                return None
            continue
        for network in info.ipv4:
            cidrs.add(str(network))
        interface = _network_bridge_interface(info)
        if interface is None:
            return None
        if interface:
            interfaces.add(interface)
        if len(cidrs) > MAX_SCOPE_NETWORKS or len(interfaces) > MAX_SCOPE_NETWORKS:
            return None
    discovered = discover_local_public_ips(deadline)
    try:
        return normalize_scope(
            EgressScope(
                host_public_ips=tuple(sorted(set(explicit_ips) | set(discovered), key=ipaddress.IPv4Address)),
                other_network_cidrs=tuple(cidrs),
                other_network_interfaces=tuple(interfaces),
            )
        )
    except ValueError:
        return None


def verify_network(docker_bin: str, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    with EGRESS_MUTATION_LOCK:
        try:
            validate_fixed_policy()
        except ValueError:
            return False
        if time.monotonic() >= deadline:
            return False
        return _verify_network(docker_bin, deadline)


def ensure_egress(
    docker_bin: str,
    nft_bin: str,
    timeout: float,
    host_public_ips: tuple[str, ...] = (),
    resolv_conf_path: str | None = None,
) -> bool:
    """Creates/verifies network, resolver and fail-closed firewall under lock."""
    deadline = time.monotonic() + timeout
    with EGRESS_MUTATION_LOCK:
        try:
            validate_fixed_policy()
            validate_host_public_ips(host_public_ips)
            if not host_public_ips:
                raise ValueError(
                    "public_egress requires explicit non-empty host_public_ips"
                )
        except ValueError:
            return False
        if time.monotonic() >= deadline:
            return False
        if resolv_conf_path is not None:
            if not ensure_resolv_conf(Path(resolv_conf_path)):
                return False
        if time.monotonic() >= deadline:
            return False
        if not _ensure_network(docker_bin, deadline):
            return False
        if time.monotonic() >= deadline:
            return False
        scope = _collect_egress_scope(docker_bin, deadline, host_public_ips)
        if scope is None or time.monotonic() >= deadline:
            return False
        if not ensure_firewall(
            nft_bin,
            max(0.0, deadline - time.monotonic()),
            scope,
        ):
            return False
        if time.monotonic() >= deadline:
            return False
        return _verify_network(docker_bin, deadline)


def verify_egress(
    docker_bin: str,
    nft_bin: str,
    timeout: float,
    host_public_ips: tuple[str, ...] = (),
    resolv_conf_path: str | None = None,
) -> bool:
    """Read-only policy, resolver and network check used before each execution."""
    deadline = time.monotonic() + timeout
    with EGRESS_MUTATION_LOCK:
        try:
            validate_fixed_policy()
            validate_host_public_ips(host_public_ips)
            if not host_public_ips:
                raise ValueError(
                    "public_egress requires explicit non-empty host_public_ips"
                )
        except ValueError:
            return False
        if time.monotonic() >= deadline:
            return False
        if resolv_conf_path is not None:
            if not verify_resolv_conf(Path(resolv_conf_path)):
                return False
        if time.monotonic() >= deadline:
            return False
        if not _verify_network(docker_bin, deadline):
            return False
        if time.monotonic() >= deadline:
            return False
        scope = _collect_egress_scope(docker_bin, deadline, host_public_ips)
        if scope is None or time.monotonic() >= deadline:
            return False
        return verify_firewall(
            nft_bin,
            max(0.0, deadline - time.monotonic()),
            scope,
        )
