"""Pure public-egress policy for the Python sandbox supervisor.

Constants and rule construction live here without subprocesses so tests can
pin the destination policy and the fixed, conflict-checked Docker network
shape. The supervisor only reads these values; a request cannot alter them.
The firewall itself is an owned `inet` nftables table applied atomically via
`nft -f`; no host FORWARD/INPUT/DOCKER-USER chain is read or changed.
"""
from __future__ import annotations

import ipaddress
import re
from dataclasses import dataclass
from typing import Iterable

EGRESS_NETWORK = "maksut-python-egress"
EGRESS_SUBNET = "172.31.254.0/24"
EGRESS_GATEWAY = "172.31.254.1"
EGRESS_BRIDGE = "maksut-pyegr"
EGRESS_NETWORK_LABEL = "maksut.python_sandbox.egress"
DEFAULT_DNS_SERVERS = ("1.1.1.1", "8.8.8.8")

NFT_TABLE = "maksut_python_sandbox"
NFT_FORWARD_CHAIN = "forward"
NFT_INPUT_CHAIN = "input"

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

MAX_DOCKER_NETWORKS = 128
MAX_HOST_PUBLIC_IPS = 64
MAX_SCOPE_NETWORKS = 256
NETWORK_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$")
BRIDGE_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,14}$")
Verdict = str


@dataclass(frozen=True)
class EgressScope:
    """Dynamic destinations and interfaces denied before public egress allow."""

    host_public_ips: tuple[str, ...] = ()
    other_network_cidrs: tuple[str, ...] = ()
    other_network_interfaces: tuple[str, ...] = ()


@dataclass(frozen=True)
class NftRule:
    """Canonical nftables rule semantics for one sandbox-scoped claim."""

    iifname: str
    verdict: Verdict
    oifname: str | None = None
    ip_daddr: ipaddress.IPv4Network | None = None
    l4proto: str | None = None
    dport: int | None = None


@dataclass(frozen=True)
class NftPolicy:
    """Complete expected contents of the owned inet table."""

    forward: tuple[NftRule, ...]
    input: tuple[NftRule, ...]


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


def validate_host_public_ips(ips: Iterable[str]) -> tuple[str, ...]:
    """Accepts bounded unique globally routable IPv4 literals for the denylist."""
    if isinstance(ips, str):
        raise ValueError("host_public_ips must be a sequence of IPv4 literals")
    values = tuple(ips)
    if len(values) > MAX_HOST_PUBLIC_IPS:
        raise ValueError("too many host_public_ips entries")
    blocked = _blocked_networks()
    seen: list[ipaddress.IPv4Address] = []
    for raw in values:
        if not isinstance(raw, str) or not raw or raw != raw.strip():
            raise ValueError("host_public_ips entries must be bare IPv4 literals")
        try:
            address = ipaddress.IPv4Address(raw)
        except ipaddress.AddressValueError as error:
            raise ValueError("host_public_ips entries must be bare IPv4 literals") from error
        if not address.is_global or any(address in net for net in blocked):
            raise ValueError("host_public_ips entries must be globally routable public IPv4")
        if address in seen:
            raise ValueError("host_public_ips entries must be unique")
        seen.append(address)
    return tuple(str(address) for address in seen)


def normalize_scope(scope: EgressScope | None) -> EgressScope:
    """Validates and canonicalizes explicit host and Docker-network denylists."""
    if scope is None:
        scope = EgressScope()
    if not isinstance(scope, EgressScope):
        raise ValueError("scope must be EgressScope")
    host_ips = validate_host_public_ips(scope.host_public_ips)
    cidrs: list[str] = []
    for raw in scope.other_network_cidrs:
        if not isinstance(raw, str):
            raise ValueError("Docker network CIDR must be a string")
        try:
            network = ipaddress.IPv4Network(raw, strict=False)
        except ValueError as error:
            raise ValueError("Docker network CIDR must be IPv4") from error
        if str(network) not in cidrs:
            cidrs.append(str(network))
    interfaces: list[str] = []
    for raw in scope.other_network_interfaces:
        if not isinstance(raw, str) or not BRIDGE_NAME_RE.fullmatch(raw):
            raise ValueError("invalid Docker bridge interface")
        if raw not in interfaces:
            interfaces.append(raw)
    if len(cidrs) > MAX_SCOPE_NETWORKS or len(interfaces) > MAX_SCOPE_NETWORKS:
        raise ValueError("egress scope is too large")
    return EgressScope(
        host_public_ips=tuple(sorted(host_ips, key=ipaddress.IPv4Address)),
        other_network_cidrs=tuple(
            sorted(cidrs, key=lambda item: ipaddress.IPv4Network(item))
        ),
        other_network_interfaces=tuple(sorted(interfaces)),
    )


def validate_fixed_policy() -> None:
    """Rejects any accidental edit that breaks the fixed policy invariants."""
    if not NETWORK_NAME_RE.fullmatch(EGRESS_NETWORK):
        raise ValueError("invalid egress network name")
    if not BRIDGE_NAME_RE.fullmatch(EGRESS_BRIDGE):
        raise ValueError("invalid egress bridge name")
    if not re.fullmatch(r"[a-z][a-z0-9_]{0,63}", NFT_TABLE):
        raise ValueError("invalid nft table name")
    if not re.fullmatch(r"[a-z][a-z0-9_]{0,31}", NFT_FORWARD_CHAIN):
        raise ValueError("invalid nft forward chain name")
    if not re.fullmatch(r"[a-z][a-z0-9_]{0,31}", NFT_INPUT_CHAIN):
        raise ValueError("invalid nft input chain name")
    subnet = ipaddress.IPv4Network(EGRESS_SUBNET, strict=True)
    if subnet.prefixlen != 24:
        raise ValueError("egress subnet must be a /24")
    gateway = ipaddress.IPv4Address(EGRESS_GATEWAY)
    if gateway not in subnet or gateway in (subnet.network_address, subnet.broadcast_address):
        raise ValueError("egress gateway must be a host address inside the subnet")
    validate_dns_servers(DEFAULT_DNS_SERVERS)


def forward_rules(
    scope: EgressScope | None = None,
) -> tuple[NftRule, ...]:
    """Ordered nftables rules for sandbox egress to public IPv4 TCP/UDP."""
    scope = normalize_scope(scope)
    rules: list[NftRule] = [
        NftRule(
            iifname=EGRESS_BRIDGE,
            verdict="drop",
            ip_daddr=ipaddress.IPv4Network(cidr, strict=True),
        )
        for cidr in BLOCKED_IPV4_CIDRS
    ]
    rules.extend(
        NftRule(
            iifname=EGRESS_BRIDGE,
            verdict="drop",
            ip_daddr=ipaddress.IPv4Network(cidr, strict=False),
        )
        for cidr in scope.other_network_cidrs
    )
    rules.extend(
        NftRule(iifname=EGRESS_BRIDGE, verdict="drop", oifname=interface)
        for interface in scope.other_network_interfaces
    )
    rules.extend(
        NftRule(
            iifname=EGRESS_BRIDGE,
            verdict="drop",
            ip_daddr=ipaddress.IPv4Network(f"{address}/32", strict=True),
        )
        for address in scope.host_public_ips
    )
    for server in DEFAULT_DNS_SERVERS:
        address = ipaddress.IPv4Network(f"{server}/32", strict=True)
        rules.extend(
            (
                NftRule(
                    iifname=EGRESS_BRIDGE,
                    verdict="accept",
                    ip_daddr=address,
                    l4proto="udp",
                    dport=53,
                ),
                NftRule(
                    iifname=EGRESS_BRIDGE,
                    verdict="accept",
                    ip_daddr=address,
                    l4proto="tcp",
                    dport=53,
                ),
            )
        )
    rules.extend(
        (
            NftRule(
                iifname=EGRESS_BRIDGE,
                verdict="drop",
                l4proto="udp",
                dport=53,
            ),
            NftRule(
                iifname=EGRESS_BRIDGE,
                verdict="drop",
                l4proto="tcp",
                dport=53,
            ),
            NftRule(iifname=EGRESS_BRIDGE, verdict="accept", l4proto="tcp"),
            NftRule(iifname=EGRESS_BRIDGE, verdict="accept", l4proto="udp"),
            NftRule(iifname=EGRESS_BRIDGE, verdict="drop"),
        )
    )
    return tuple(rules)


def input_rules() -> tuple[NftRule, ...]:
    """All sandbox traffic addressed to host-local sockets is dropped."""
    return (NftRule(iifname=EGRESS_BRIDGE, verdict="drop"),)


def nft_policy(scope: EgressScope | None = None) -> NftPolicy:
    """Returns the expected forward and input chain rules."""
    return NftPolicy(forward=forward_rules(scope), input=input_rules())


def nft_rule_line(rule: NftRule) -> str:
    """Renders one canonical rule as a single nft script line."""
    parts = [f'iifname "{rule.iifname}"']
    if rule.oifname is not None:
        parts.extend(("oifname", f'"{rule.oifname}"'))
    if rule.ip_daddr is not None:
        parts.extend(("ip", "daddr", str(rule.ip_daddr)))
    if rule.l4proto is not None:
        parts.extend(("ip", "protocol", rule.l4proto))
        if rule.dport is not None:
            parts.extend((rule.l4proto, "dport", str(rule.dport)))
    parts.append(rule.verdict)
    return " ".join(parts)


def nft_script(scope: EgressScope | None = None, replace: bool = False) -> str:
    """Builds the complete table script applied in one `nft -f` transaction."""
    policy = nft_policy(scope)
    lines: list[str] = []
    if replace:
        lines.append(f"delete table inet {NFT_TABLE}")
    lines.extend(
        (
            f"table inet {NFT_TABLE} {{",
            f"    chain {NFT_FORWARD_CHAIN} {{",
            "        type filter hook forward priority 0; policy accept;",
        )
    )
    lines.extend(f"        {nft_rule_line(rule)}" for rule in policy.forward)
    lines.extend(
        (
            "    }",
            f"    chain {NFT_INPUT_CHAIN} {{",
            "        type filter hook input priority 0; policy accept;",
        )
    )
    lines.extend(f"        {nft_rule_line(rule)}" for rule in policy.input)
    lines.extend(("    }", "}"))
    return "\n".join(lines) + "\n"


def container_network_flags(public_egress: bool) -> tuple[str, ...]:
    """Docker run network/DNS flags for the selected egress mode."""
    if not public_egress:
        return ("--network=none",)
    flags: list[str] = [f"--network={EGRESS_NETWORK}"]
    flags.extend(f"--dns={server}" for server in DEFAULT_DNS_SERVERS)
    return tuple(flags)
