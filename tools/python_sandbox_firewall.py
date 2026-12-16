"""Bounded iptables policy for the Python sandbox public egress.

Only the supervisor-owned chains and scoped jumps are touched. Any missing
prerequisite, failed command, malformed snapshot or drifting rule returns
False so the supervisor stays unhealthy and refuses Python (fail closed).
"""
from __future__ import annotations

import ipaddress
import threading
import time

from python_sandbox_policy import (
    EGRESS_BRIDGE,
    FORWARD_CHAIN,
    FORWARD_CHAIN6,
    INPUT_CHAIN,
    INPUT_CHAIN6,
    EgressScope,
    deny_rules,
    forward_rules,
    guard_spec,
    input_rules,
    jump_spec,
    normalize_scope,
    validate_fixed_policy,
)
from python_sandbox_runtime import run_bounded

IPTABLES_OUTPUT_CAP = 4096
POLICY_SNAPSHOT_CAP = 1024 * 1024

# Shared by firewall ensure/verify and network ensure_egress/verify_egress so
# concurrent recoveries serialise all mutations and final rereads.
EGRESS_MUTATION_LOCK = threading.RLock()


def _normalize_rule(tokens: tuple[str, ...]) -> tuple[str, ...]:
    """Canonicalizes module noise and /32 forms so -S output compares safely."""
    normalized: list[str] = []
    index = 0
    while index < len(tokens):
        token = tokens[index]
        if (
            token == "-m"
            and index + 1 < len(tokens)
            and tokens[index + 1] in ("tcp", "udp")
        ):
            index += 2
            continue
        if token in ("-d", "-s") and index + 1 < len(tokens):
            value = tokens[index + 1]
            try:
                network = ipaddress.ip_network(value, strict=False)
                if isinstance(network, ipaddress.IPv4Network):
                    value = str(network)
            except ValueError:
                pass
            normalized.extend((token, value))
            index += 2
            continue
        normalized.append(token)
        index += 1
    return tuple(normalized)


def read_filter_table(
    binary: str, deadline: float
) -> dict[str, list[tuple[str, ...]]] | None:
    result = run_bounded(
        binary,
        ["-w", "-t", "filter", "-S"],
        deadline,
        POLICY_SNAPSHOT_CAP,
    )
    if result is None:
        return None
    code, output, _stderr = result
    if code != 0 or len(output) >= POLICY_SNAPSHOT_CAP:
        return None
    try:
        text = output.decode("utf-8")
    except UnicodeDecodeError:
        return None
    chains: dict[str, list[tuple[str, ...]]] = {}
    for line in text.splitlines():
        tokens = line.split()
        if not tokens:
            continue
        if tokens[0] == "-P" and len(tokens) == 3:
            chains.setdefault(tokens[1], [])
        elif tokens[0] == "-N" and len(tokens) == 2:
            chains.setdefault(tokens[1], [])
        elif tokens[0] == "-A" and len(tokens) >= 3:
            chains.setdefault(tokens[1], []).append(
                _normalize_rule(tuple(tokens[2:]))
            )
        else:
            return None
    return chains


def _mutate(binary: str, args: list[str], deadline: float) -> bool:
    result = run_bounded(
        binary, ["-w", "-t", "filter", *args], deadline, IPTABLES_OUTPUT_CAP
    )
    return result is not None and result[0] == 0


def _ensure_guard(binary: str, parent: str, bridge: str, deadline: float) -> bool:
    table = read_filter_table(binary, deadline)
    if table is None or parent not in table:
        return False
    guard = _normalize_rule(guard_spec(bridge))
    rules = table[parent]
    if rules and rules[0] == guard:
        return True
    if not _mutate(binary, ["-I", parent, "1", *guard_spec(bridge)], deadline):
        return False
    table = read_filter_table(binary, deadline)
    if table is None or parent not in table or not table[parent]:
        return False
    return table[parent][0] == guard


def _normalize_parent(
    binary: str, parent: str, bridge: str, target: str, deadline: float
) -> bool:
    jump_raw = jump_spec(bridge, target)
    jump = _normalize_rule(jump_raw)
    guard = _normalize_rule(guard_spec(bridge))
    table = read_filter_table(binary, deadline)
    if table is None or parent not in table:
        return False
    rules = table[parent]
    if not rules or rules[0] != jump:
        if not _mutate(binary, ["-I", parent, "1", *jump_raw], deadline):
            return False
        table = read_filter_table(binary, deadline)
        if table is None or parent not in table:
            return False
        rules = table[parent]
    extra = [
        index
        for index, rule in enumerate(rules, start=1)
        if index != 1 and (rule == jump or rule == guard)
    ]
    for index in sorted(extra, reverse=True):
        if not _mutate(binary, ["-D", parent, str(index)], deadline):
            return False
    table = read_filter_table(binary, deadline)
    if table is None or parent not in table:
        return False
    rules = table[parent]
    if not rules or rules[0] != jump:
        return False
    if sum(1 for rule in rules if rule == jump) != 1:
        return False
    return not any(rule == guard for rule in rules)


def _ensure_chain_and_jump(
    binary: str,
    parent: str,
    target: str,
    desired_raw: tuple[tuple[str, ...], ...],
    desired: tuple[tuple[str, ...], ...],
    bridge: str,
    deadline: float,
) -> bool:
    table = read_filter_table(binary, deadline)
    if table is None or parent not in table:
        return False
    current = table.get(target)
    if current == list(desired):
        return _normalize_parent(binary, parent, bridge, target, deadline)
    if not _ensure_guard(binary, parent, bridge, deadline):
        return False
    if current is not None:
        if not _mutate(binary, ["-F", target], deadline):
            return False
    elif not _mutate(binary, ["-N", target], deadline):
        return False
    for rule in desired_raw:
        if not _mutate(binary, ["-A", target, *rule], deadline):
            return False
    table = read_filter_table(binary, deadline)
    if table is None or table.get(target) != list(desired):
        return False
    return _normalize_parent(binary, parent, bridge, target, deadline)


def _expected_rules(
    rules: tuple[tuple[str, ...], ...],
) -> tuple[tuple[str, ...], ...]:
    return tuple(_normalize_rule(rule) for rule in rules)


def ensure_firewall(
    iptables_bin: str,
    ip6tables_bin: str,
    timeout: float,
    scope: EgressScope | None = None,
) -> bool:
    """Creates/verifies own filter chains and scoped jumps, fail closed."""
    with EGRESS_MUTATION_LOCK:
        try:
            validate_fixed_policy()
            scope = normalize_scope(scope)
        except ValueError:
            return False
        deadline = time.monotonic() + timeout
        bridge = EGRESS_BRIDGE
        forward_raw = forward_rules(scope)
        forward = _expected_rules(forward_raw)
        input_raw = input_rules()
        input_expected = _expected_rules(input_raw)
        deny_raw = deny_rules()
        deny = _expected_rules(deny_raw)

        v4 = read_filter_table(iptables_bin, deadline)
        if v4 is None:
            return False
        for chain in ("DOCKER-USER", "FORWARD", "INPUT"):
            if chain not in v4:
                return False
        docker_user_hook = _normalize_rule(("-j", "DOCKER-USER"))
        if not v4["FORWARD"] or v4["FORWARD"][0] != docker_user_hook:
            return False
        if not _ensure_chain_and_jump(
            iptables_bin,
            "DOCKER-USER",
            FORWARD_CHAIN,
            forward_raw,
            forward,
            bridge,
            deadline,
        ):
            return False
        if not _ensure_chain_and_jump(
            iptables_bin,
            "INPUT",
            INPUT_CHAIN,
            input_raw,
            input_expected,
            bridge,
            deadline,
        ):
            return False

        v6 = read_filter_table(ip6tables_bin, deadline)
        if v6 is None:
            return False
        for chain in ("FORWARD", "INPUT"):
            if chain not in v6:
                return False
        for parent, target in (
            ("FORWARD", FORWARD_CHAIN6),
            ("INPUT", INPUT_CHAIN6),
        ):
            if not _ensure_chain_and_jump(
                ip6tables_bin,
                parent,
                target,
                deny_raw,
                deny,
                bridge,
                deadline,
            ):
                return False
        return _verify_firewall(iptables_bin, ip6tables_bin, deadline, scope)


def _verify_firewall(
    iptables_bin: str,
    ip6tables_bin: str,
    deadline: float,
    scope: EgressScope | None = None,
) -> bool:
    try:
        scope = normalize_scope(scope)
    except ValueError:
        return False
    bridge = EGRESS_BRIDGE
    guard = _normalize_rule(guard_spec(bridge))
    forward = _expected_rules(forward_rules(scope))
    input_expected = _expected_rules(input_rules())
    deny = _expected_rules(deny_rules())

    v4 = read_filter_table(iptables_bin, deadline)
    if v4 is None:
        return False
    for chain in ("DOCKER-USER", "FORWARD", "INPUT", FORWARD_CHAIN, INPUT_CHAIN):
        if chain not in v4:
            return False
    docker_user_hook = _normalize_rule(("-j", "DOCKER-USER"))
    if not v4["FORWARD"] or v4["FORWARD"][0] != docker_user_hook:
        return False
    forward_jump = _normalize_rule(jump_spec(bridge, FORWARD_CHAIN))
    input_jump = _normalize_rule(jump_spec(bridge, INPUT_CHAIN))
    docker_user = v4["DOCKER-USER"]
    if not docker_user or docker_user[0] != forward_jump:
        return False
    if sum(1 for rule in docker_user if rule == forward_jump) != 1:
        return False
    if guard in docker_user:
        return False
    if v4[FORWARD_CHAIN] != list(forward):
        return False
    input_chain = v4["INPUT"]
    if not input_chain or input_chain[0] != input_jump:
        return False
    if sum(1 for rule in input_chain if rule == input_jump) != 1:
        return False
    if guard in input_chain:
        return False
    if v4[INPUT_CHAIN] != list(input_expected):
        return False

    v6 = read_filter_table(ip6tables_bin, deadline)
    if v6 is None:
        return False
    for chain, target in (
        ("FORWARD", FORWARD_CHAIN6),
        ("INPUT", INPUT_CHAIN6),
    ):
        if chain not in v6 or target not in v6:
            return False
        jump = _normalize_rule(jump_spec(bridge, target))
        rules = v6[chain]
        if not rules or rules[0] != jump:
            return False
        if sum(1 for rule in rules if rule == jump) != 1:
            return False
        if guard in rules:
            return False
        if v6[target] != list(deny):
            return False
    return True


def verify_firewall(
    iptables_bin: str,
    ip6tables_bin: str,
    timeout: float,
    scope: EgressScope | None = None,
) -> bool:
    """Read-only check of the installed v4/v6 chains and scoped jumps."""
    with EGRESS_MUTATION_LOCK:
        try:
            validate_fixed_policy()
            scope = normalize_scope(scope)
        except ValueError:
            return False
        return _verify_firewall(
            iptables_bin, ip6tables_bin, time.monotonic() + timeout, scope
        )
