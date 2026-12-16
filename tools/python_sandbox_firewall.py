"""Bounded nftables policy for the Python sandbox public egress.

The supervisor owns one `inet` table (`maksut_python_sandbox`) with base
chains `forward` and `input` scoped to the sandbox interface. The complete
table is applied in one `nft -f -` transaction and verified by parsing a
bounded `nft --json list table` snapshot. No host FORWARD/INPUT/DOCKER-USER
chain is read or changed. Any missing prerequisite, malformed snapshot,
failed transaction or drifting rule returns False so the supervisor stays
unhealthy and refuses Python (fail closed).
"""
from __future__ import annotations

import ipaddress
import json
import re
import threading
import time

from python_sandbox_policy import (
    NFT_FORWARD_CHAIN,
    NFT_INPUT_CHAIN,
    NFT_TABLE,
    EgressScope,
    NftPolicy,
    NftRule,
    normalize_scope,
    nft_policy,
    nft_script,
    validate_fixed_policy,
)
from python_sandbox_runtime import run_bounded

POLICY_SNAPSHOT_CAP = 1024 * 1024
POLICY_SCRIPT_CAP = 256 * 1024
POLICY_APPLY_CAP = 64 * 1024
MISSING_TABLE_RE = re.compile(
    r"(?im)(?:no such (?:table|file|object)|does not exist|"
    r"could not process rule: no such)"
)

# Shared by firewall ensure/verify and network ensure_egress/verify_egress so
# concurrent recoveries serialise all mutations and final rereads.
EGRESS_MUTATION_LOCK = threading.RLock()


def _parse_protocol(value: object) -> str | None:
    if isinstance(value, str):
        lowered = value.lower()
        if lowered in ("tcp", "udp"):
            return lowered
        if lowered in ("6", "17"):
            return "tcp" if lowered == "6" else "udp"
        return None
    if isinstance(value, int) and not isinstance(value, bool):
        if value == 6:
            return "tcp"
        if value == 17:
            return "udp"
    return None


def _parse_network(value: object) -> ipaddress.IPv4Network | None:
    if isinstance(value, str):
        try:
            return ipaddress.IPv4Network(value, strict=False)
        except ValueError:
            return None
    if isinstance(value, dict) and set(value) == {"prefix"}:
        prefix = value["prefix"]
        if not isinstance(prefix, dict):
            return None
        address = prefix.get("addr")
        length = prefix.get("len")
        if (
            not isinstance(address, str)
            or isinstance(length, bool)
            or not isinstance(length, int)
            or not 0 <= length <= 32
        ):
            return None
        try:
            return ipaddress.IPv4Network(f"{address}/{length}", strict=False)
        except ValueError:
            return None
    return None


def _parse_dport(value: object) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        port = value
    elif isinstance(value, str) and value.isdigit():
        port = int(value)
    else:
        return None
    if not 0 <= port <= 65535:
        return None
    return port


def _parse_rule_expr(expr: object) -> NftRule | None:
    if not isinstance(expr, list) or not expr:
        return None
    iifname: str | None = None
    oifname: str | None = None
    ip_daddr: ipaddress.IPv4Network | None = None
    l4proto: str | None = None
    dport: int | None = None
    verdict: str | None = None
    for expression in expr:
        if not isinstance(expression, dict) or len(expression) != 1:
            return None
        key, value = next(iter(expression.items()))
        if verdict is not None:
            return None
        if key in ("drop", "accept"):
            if value is not None:
                return None
            verdict = key
            continue
        if key != "match" or not isinstance(value, dict):
            return None
        if value.get("op") != "==":
            return None
        left = value.get("left")
        right = value.get("right")
        if not isinstance(left, dict) or len(left) != 1:
            return None
        kind, selector = next(iter(left.items()))
        if not isinstance(selector, dict):
            return None
        if kind == "meta":
            meta_key = selector.get("key")
            if meta_key in ("iifname", "oifname"):
                if not isinstance(right, str) or not right:
                    return None
                if meta_key == "iifname":
                    if iifname is not None:
                        return None
                    iifname = right
                else:
                    if oifname is not None:
                        return None
                    oifname = right
            elif meta_key == "l4proto":
                protocol = _parse_protocol(right)
                if protocol is None or (l4proto is not None and l4proto != protocol):
                    return None
                l4proto = protocol
            else:
                return None
            continue
        if kind != "payload":
            return None
        protocol = selector.get("protocol")
        field = selector.get("field")
        if protocol == "ip" and field == "daddr":
            network = _parse_network(right)
            if network is None or ip_daddr is not None:
                return None
            ip_daddr = network
        elif protocol == "ip" and field == "protocol":
            parsed_protocol = _parse_protocol(right)
            if parsed_protocol is None or (
                l4proto is not None and l4proto != parsed_protocol
            ):
                return None
            l4proto = parsed_protocol
        elif protocol in ("tcp", "udp") and field == "dport":
            if l4proto is not None and l4proto != protocol:
                return None
            parsed_dport = _parse_dport(right)
            if parsed_dport is None or dport is not None:
                return None
            l4proto = protocol
            dport = parsed_dport
        else:
            return None
    if verdict is None or iifname is None:
        return None
    return NftRule(
        iifname=iifname,
        verdict=verdict,
        oifname=oifname,
        ip_daddr=ip_daddr,
        l4proto=l4proto,
        dport=dport,
    )


def parse_policy_json(output: bytes) -> NftPolicy | None:
    """Parses one bounded `nft --json list table` snapshot strictly."""
    if len(output) >= POLICY_SNAPSHOT_CAP:
        return None
    try:
        document = json.loads(output.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return None
    if not isinstance(document, dict) or set(document) != {"nftables"}:
        return None
    entries = document.get("nftables")
    if not isinstance(entries, list):
        return None
    table_seen = False
    chains: set[str] = set()
    rules: dict[str, list[NftRule]] = {
        NFT_FORWARD_CHAIN: [],
        NFT_INPUT_CHAIN: [],
    }
    for entry in entries:
        if not isinstance(entry, dict) or len(entry) != 1:
            return None
        kind, value = next(iter(entry.items()))
        if kind == "metainfo":
            if not isinstance(value, dict):
                return None
            continue
        if not isinstance(value, dict):
            return None
        if value.get("family") != "inet" or value.get("table") != NFT_TABLE:
            if kind == "table":
                if value.get("family") != "inet" or value.get("name") != NFT_TABLE:
                    return None
            else:
                return None
        if kind == "table":
            if value.get("name") != NFT_TABLE or table_seen:
                return None
            table_seen = True
            continue
        if kind == "chain":
            name = value.get("name")
            if name not in (NFT_FORWARD_CHAIN, NFT_INPUT_CHAIN) or name in chains:
                return None
            if (
                value.get("type") != "filter"
                or value.get("hook") != name
                or value.get("prio") not in (0, "filter")
                or value.get("policy", "accept") != "accept"
            ):
                return None
            chains.add(name)
            continue
        if kind == "rule":
            chain = value.get("chain")
            if chain not in rules:
                return None
            rule = _parse_rule_expr(value.get("expr"))
            if rule is None:
                return None
            rules[chain].append(rule)
            continue
        return None
    if not table_seen or chains != {NFT_FORWARD_CHAIN, NFT_INPUT_CHAIN}:
        return None
    return NftPolicy(
        forward=tuple(rules[NFT_FORWARD_CHAIN]),
        input=tuple(rules[NFT_INPUT_CHAIN]),
    )


def read_nft_policy(
    nft_bin: str, deadline: float
) -> tuple[str, NftPolicy | None]:
    """Returns ('ok', policy), ('missing', None), ('drift', None) or ('error'|'malformed', None)."""
    result = run_bounded(
        nft_bin,
        ["--json", "list", "table", "inet", NFT_TABLE],
        deadline,
        POLICY_SNAPSHOT_CAP,
    )
    if result is None:
        return "error", None
    code, output, stderr = result
    if code != 0:
        if MISSING_TABLE_RE.search(stderr.decode("utf-8", errors="replace")):
            return "missing", None
        return "error", None
    if len(output) >= POLICY_SNAPSHOT_CAP:
        return "error", None
    policy = parse_policy_json(output)
    if policy is not None:
        return "ok", policy
    try:
        document = json.loads(output.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return "malformed", None
    if (
        not isinstance(document, dict)
        or set(document) != {"nftables"}
        or not isinstance(document.get("nftables"), list)
    ):
        return "malformed", None
    has_table = any(
        isinstance(entry, dict)
        and "table" in entry
        and isinstance(entry["table"], dict)
        and entry["table"].get("name") == NFT_TABLE
        for entry in document["nftables"]
    )
    if not has_table:
        return "missing", None
    return "drift", None


def ensure_firewall(
    nft_bin: str,
    timeout: float,
    scope: EgressScope | None = None,
) -> bool:
    """Creates or atomically replaces the owned nftables table, fail closed."""
    with EGRESS_MUTATION_LOCK:
        try:
            validate_fixed_policy()
            scope = normalize_scope(scope)
        except ValueError:
            return False
        deadline = time.monotonic() + timeout
        expected = nft_policy(scope)
        status, current = read_nft_policy(nft_bin, deadline)
        if status in ("error", "malformed"):
            return False
        if status == "ok" and current == expected:
            return True
        script = nft_script(
            scope, replace=status in ("ok", "drift")
        ).encode("utf-8")
        if len(script) > POLICY_SCRIPT_CAP:
            return False
        applied = run_bounded(
            nft_bin,
            ["-f", "-"],
            deadline,
            POLICY_APPLY_CAP,
            stdin_bytes=script,
        )
        if applied is None or applied[0] != 0 or len(applied[1]) >= POLICY_APPLY_CAP:
            return False
        after_status, after = read_nft_policy(nft_bin, deadline)
        return after_status == "ok" and after == expected


def verify_firewall(
    nft_bin: str,
    timeout: float,
    scope: EgressScope | None = None,
) -> bool:
    """Read-only strict semantic check of the owned nftables table."""
    with EGRESS_MUTATION_LOCK:
        try:
            validate_fixed_policy()
            scope = normalize_scope(scope)
        except ValueError:
            return False
        deadline = time.monotonic() + timeout
        expected = nft_policy(scope)
        status, current = read_nft_policy(nft_bin, deadline)
        return status == "ok" and current == expected
