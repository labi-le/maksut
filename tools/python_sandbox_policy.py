"""Pure public-egress policy for the Python sandbox supervisor.

Constants and rule construction live here without subprocesses so tests can
pin the destination policy and the fixed, conflict-checked Docker network
shape. The supervisor only reads these values; a request cannot alter them.
"""
from __future__ import annotations

import ipaddress
import re
from typing import Iterable

EGRESS_NETWORK = "maksut-python-egress"
EGRESS_SUBNET = "172.31.254.0/24"
EGRESS_GATEWAY = "172.31.254.1"
EGRESS_BRIDGE = "maksut-pyegr"
EGRESS_NETWORK_LABEL = "maksut.python_sandbox.egress"
DEFAULT_DNS_SERVERS = ("1.1.1.1", "8.8.8.8")

# Destination IPv4 prefixes denied before the TCP/UDP allow rules. IPv6, ICMP
# and every protocol other than TCP/UDP fall through to the final DROP.
BLOCKED_IPV4_CIDRS = (
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.88.99.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/4",
    "240.0.0.0/4",
)

FORWARD_CHAIN = "MAKSUT-PY-FWD"
INPUT_CHAIN = "MAKSUT-PY-IN"
FORWARD_CHAIN6 = "MAKSUT-PY-FWD6"
INPUT_CHAIN6 = "MAKSUT-PY-IN6"

MAX_DOCKER_NETWORKS = 128
NETWORK_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$")
BRIDGE_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,14}$")


def _blocked_networks() -> tuple[ipaddress.IPv4Network, ...]:
    return tuple(
        ipaddress.IPv4Network(cidr, strict=True) for cidr in BLOCKED_IPV4_CIDRS
    )


def validate_dns_servers(servers: Iterable[str]) -> tuple[str, ...]:
    """Accepts only unique globally routable public IPv4 DNS literals."""
    if isinstance(servers, str):
        raise ValueError("dns servers must be a sequence of IPv4 literals")
    values = tuple(servers)
    if not values:
        raise ValueError("dns servers must not be empty")
    blocked = _blocked_networks()
    seen: list[ipaddress.IPv4Address] = []
    for raw in values:
        if not isinstance(raw, str) or not raw or raw != raw.strip():
            raise ValueError("dns server must be a bare IPv4 literal")
        try:
            address = ipaddress.IPv4Address(raw)
        except ipaddress.AddressValueError as error:
            raise ValueError("dns server must be a bare IPv4 literal") from error
        if not address.is_global or any(address in net for net in blocked):
            raise ValueError("dns server must be a globally routable public IPv4")
        if address in seen:
            raise ValueError("dns servers must be unique")
        seen.append(address)
    return tuple(str(address) for address in seen)


def validate_fixed_policy() -> None:
    """Rejects any accidental edit that breaks the fixed policy invariants."""
    if not NETWORK_NAME_RE.fullmatch(EGRESS_NETWORK):
        raise ValueError("invalid egress network name")
    if not BRIDGE_NAME_RE.fullmatch(EGRESS_BRIDGE):
        raise ValueError("invalid egress bridge name")
    subnet = ipaddress.IPv4Network(EGRESS_SUBNET, strict=True)
    if subnet.prefixlen != 24:
        raise ValueError("egress subnet must be a /24")
    gateway = ipaddress.IPv4Address(EGRESS_GATEWAY)
    if gateway not in subnet or gateway in (subnet.network_address, subnet.broadcast_address):
        raise ValueError("egress gateway must be a host address inside the subnet")
    validate_dns_servers(DEFAULT_DNS_SERVERS)


def forward_rules() -> tuple[tuple[str, ...], ...]:
    """Ordered iptables rules for sandbox egress to public IPv4 TCP/UDP."""
    rules: list[tuple[str, ...]] = [
        ("-d", cidr, "-j", "DROP") for cidr in BLOCKED_IPV4_CIDRS
    ]
    for server in DEFAULT_DNS_SERVERS:
        rules.append(
            (
                "-d",
                f"{server}/32",
                "-p",
                "udp",
                "-m",
                "udp",
                "--dport",
                "53",
                "-j",
                "ACCEPT",
            )
        )
        rules.append(
            (
                "-d",
                f"{server}/32",
                "-p",
                "tcp",
                "-m",
                "tcp",
                "--dport",
                "53",
                "-j",
                "ACCEPT",
            )
        )
    rules.extend(
        (
            ("-p", "udp", "-m", "udp", "--dport", "53", "-j", "DROP"),
            ("-p", "tcp", "-m", "tcp", "--dport", "53", "-j", "DROP"),
            ("-p", "tcp", "-j", "ACCEPT"),
            ("-p", "udp", "-j", "ACCEPT"),
            ("-j", "DROP"),
        )
    )
    return tuple(rules)


def input_rules() -> tuple[tuple[str, ...], ...]:
    """All sandbox traffic addressed to host-local sockets is dropped."""
    return (("-j", "DROP"),)


def deny_rules() -> tuple[tuple[str, ...], ...]:
    """IPv6 and other denied families fall through to one unconditional drop."""
    return (("-j", "DROP"),)


def container_network_flags(public_egress: bool) -> tuple[str, ...]:
    """Docker run network/DNS flags for the selected egress mode."""
    if not public_egress:
        return ("--network=none",)
    flags: list[str] = [f"--network={EGRESS_NETWORK}"]
    flags.extend(f"--dns={server}" for server in DEFAULT_DNS_SERVERS)
    return tuple(flags)


def jump_spec(bridge: str, target_chain: str) -> tuple[str, ...]:
    return ("-i", bridge, "-j", target_chain)


def guard_spec(bridge: str) -> tuple[str, ...]:
    return ("-i", bridge, "-j", "DROP")
