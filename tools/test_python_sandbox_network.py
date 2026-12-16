import ipaddress
import json
import pathlib
import sys
import threading
import time
import unittest
from unittest import mock

TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import python_sandbox_firewall as firewall
import python_sandbox_network as network
import python_sandbox_policy as policy


def _route_line(iface, destination, mask):
    def le(ip):
        return f"{int.from_bytes(ipaddress.IPv4Address(ip).packed, 'little'):08X}"

    return f"{iface}\t{le(destination)}\t00000000\t0001\t0\t0\t0\t{le(mask)}\t0\t0\t0"


class PolicyTests(unittest.TestCase):
    def test_default_off_and_public_container_flags(self):
        self.assertEqual(policy.container_network_flags(False), ("--network=none",))
        flags = policy.container_network_flags(True)
        self.assertEqual(flags[0], f"--network={policy.EGRESS_NETWORK}")
        self.assertNotIn("--network=none", flags)
        self.assertNotIn("--network=host", flags)
        self.assertNotIn("--network=bridge", flags)
        self.assertEqual(flags[1], "--mount")
        self.assertEqual(
            flags[2],
            "type=bind,source=/run/maksut-python-sandbox/resolv.conf,"
            "target=/etc/resolv.conf,readonly=true",
        )
        self.assertFalse(any(str(flag).startswith("--dns=") for flag in flags))
        custom = policy.container_network_flags(True, "/tmp/sandbox/resolv.conf")
        self.assertEqual(
            custom[2],
            "type=bind,source=/tmp/sandbox/resolv.conf,"
            "target=/etc/resolv.conf,readonly=true",
        )
        for bad in ("", "a,b", "a\nb"):
            with self.assertRaises(ValueError):
                policy.container_network_flags(True, bad)

    def test_blocked_cidrs_include_required_special_ranges(self):
        required = (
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
        for cidr in required:
            self.assertIn(cidr, policy.BLOCKED_IPV4_CIDRS)
        for cidr in policy.BLOCKED_IPV4_CIDRS:
            ipaddress.IPv4Network(cidr, strict=True)

    def _action(self, rules, destination, protocol, dport, oifname=None):
        address = ipaddress.IPv4Address(destination)
        for rule in rules:
            if rule.iifname != policy.EGRESS_BRIDGE:
                continue
            if rule.oifname is not None and rule.oifname != oifname:
                continue
            if rule.ip_daddr is not None and address not in rule.ip_daddr:
                continue
            if rule.l4proto is not None:
                if rule.l4proto != protocol:
                    continue
                if rule.dport is not None and rule.dport != dport:
                    continue
            elif rule.dport is not None:
                continue
            return rule.verdict
        return "drop"

    def test_forward_rules_deny_private_host_and_special_before_allow(self):
        rules = policy.forward_rules()
        self.assertEqual(
            rules[-1],
            policy.NftRule(
                iifname=policy.EGRESS_BRIDGE,
                verdict="drop",
            ),
        )
        self.assertEqual(
            self._action(rules, "93.184.216.34", "tcp", 443), "accept"
        )
        self.assertEqual(
            self._action(rules, "93.184.216.34", "udp", 443), "accept"
        )
        self.assertEqual(
            self._action(rules, "192.168.1.1", "udp", 53), "accept"
        )
        self.assertEqual(
            self._action(rules, "192.168.1.1", "tcp", 53), "accept"
        )
        for port, protocol in ((443, "tcp"), (443, "udp"), (80, "tcp")):
            self.assertEqual(
                self._action(rules, "192.168.1.1", protocol, port), "drop"
            )
        for blocked in (
            "127.0.0.1",
            "10.0.0.1",
            "100.64.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.0.2.1",
            "192.168.1.2",
            "198.18.0.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
        ):
            self.assertEqual(
                self._action(rules, blocked, "tcp", 443), "drop", blocked
            )
            self.assertEqual(
                self._action(rules, blocked, "udp", 53), "drop", blocked
            )
        self.assertEqual(
            self._action(rules, "93.184.216.34", "icmp", 0), "drop"
        )

    def test_dns_allowlist_is_exact_router_only(self):
        rules = policy.forward_rules()
        self.assertEqual(policy.DEFAULT_DNS_SERVERS, ("192.168.1.1",))
        for server in policy.DEFAULT_DNS_SERVERS:
            self.assertEqual(self._action(rules, server, "udp", 53), "accept")
            self.assertEqual(self._action(rules, server, "tcp", 53), "accept")
            self.assertEqual(self._action(rules, server, "udp", 443), "drop")
            self.assertEqual(self._action(rules, server, "tcp", 443), "drop")
        # Port 53 to any other IPv4, public or private, is dropped.
        for host in ("9.9.9.9", "1.1.1.1", "8.8.8.8", "192.168.1.2"):
            self.assertEqual(self._action(rules, host, "udp", 53), "drop", host)
            self.assertEqual(self._action(rules, host, "tcp", 53), "drop", host)
        self.assertEqual(self._action(rules, "9.9.9.9", "tcp", 443), "accept")
        self.assertEqual(self._action(rules, "9.9.9.9", "udp", 443), "accept")

    def test_scope_host_public_and_other_docker_networks_deny_before_allow(self):
        scope = policy.normalize_scope(
            policy.EgressScope(
                host_public_ips=("93.100.194.40",),
                other_network_cidrs=("93.184.216.0/24",),
                other_network_interfaces=("br-pubnet",),
            )
        )
        rules = policy.forward_rules(scope)
        self.assertEqual(
            self._action(rules, "93.184.216.20", "tcp", 443), "drop"
        )
        self.assertEqual(
            self._action(
                rules, "93.184.216.34", "tcp", 443, oifname="br-pubnet"
            ),
            "drop",
        )
        self.assertEqual(
            self._action(rules, "93.100.194.40", "tcp", 443), "drop"
        )
        self.assertEqual(
            self._action(rules, "93.100.194.40", "udp", 53), "drop"
        )
        self.assertEqual(
            self._action(rules, "93.184.217.34", "tcp", 443), "accept"
        )
        interface = policy.NftRule(
            iifname=policy.EGRESS_BRIDGE,
            verdict="drop",
            oifname="br-pubnet",
        )
        drop = policy.NftRule(
            iifname=policy.EGRESS_BRIDGE,
            verdict="drop",
            ip_daddr=ipaddress.IPv4Network("93.184.216.0/24"),
        )
        host_drop = policy.NftRule(
            iifname=policy.EGRESS_BRIDGE,
            verdict="drop",
            ip_daddr=ipaddress.IPv4Network("93.100.194.40/32"),
        )
        self.assertIn(interface, rules)
        self.assertIn(drop, rules)
        self.assertIn(host_drop, rules)
        tcp_allow = policy.NftRule(
            iifname=policy.EGRESS_BRIDGE,
            verdict="accept",
            l4proto="tcp",
        )
        udp_allow = policy.NftRule(
            iifname=policy.EGRESS_BRIDGE,
            verdict="accept",
            l4proto="udp",
        )
        for rule in (interface, drop, host_drop):
            self.assertLess(rules.index(rule), rules.index(tcp_allow))
            self.assertLess(rules.index(rule), rules.index(udp_allow))
        self.assertEqual(policy.forward_rules(), policy.forward_rules(None))
        self.assertNotIn(host_drop, policy.forward_rules())

    def test_host_public_ip_validation_and_scope_bounds(self):
        self.assertEqual(
            policy.validate_host_public_ips(("93.100.194.40",)),
            ("93.100.194.40",),
        )
        for bad in (
            ("192.168.1.2",),
            ("127.0.0.1",),
            ("100.64.0.1",),
            ("93.100.194.40", "93.100.194.40"),
            ("server.labile.cc",),
        ):
            with self.assertRaises(ValueError, msg=bad):
                policy.validate_host_public_ips(bad)
        with self.assertRaises(ValueError):
            policy.validate_host_public_ips("93.100.194.40")
        with self.assertRaises(ValueError):
            policy.validate_host_public_ips(
                tuple(f"93.100.194.{index}" for index in range(65))
            )
        with self.assertRaises(ValueError):
            policy.forward_rules(
                policy.EgressScope(other_network_interfaces=("bad/name",))
            )
        with self.assertRaises(ValueError):
            policy.forward_rules(
                policy.EgressScope(other_network_cidrs=("2001:db8::/32",))
            )

    def test_dns_validation_accepts_only_fixed_router(self):
        self.assertEqual(
            policy.validate_dns_servers(("192.168.1.1",)),
            ("192.168.1.1",),
        )
        self.assertEqual(
            policy.validate_dns_servers(policy.DEFAULT_DNS_SERVERS),
            ("192.168.1.1",),
        )
        for bad in (
            (),
            ("1.1.1.1",),
            ("8.8.8.8",),
            ("192.168.1.1", "8.8.8.8"),
            ("192.168.1.2",),
            ("100.64.0.1",),
            ("127.0.0.1",),
            ("169.254.169.254",),
            ("224.0.0.1",),
            ("192.168.1.1", "192.168.1.1"),
            ("dns.example.com",),
            ("192.168.1.1 ",),
        ):
            with self.assertRaises(ValueError, msg=bad):
                policy.validate_dns_servers(bad)

    def test_fixed_policy_and_nft_table_and_script(self):
        policy.validate_fixed_policy()
        self.assertEqual(
            policy.input_rules(),
            (
                policy.NftRule(
                    iifname=policy.EGRESS_BRIDGE,
                    verdict="drop",
                ),
            ),
        )
        nft = policy.nft_policy()
        self.assertEqual(nft.forward, policy.forward_rules())
        self.assertEqual(nft.input, policy.input_rules())
        script = policy.nft_script()
        self.assertTrue(script.startswith(f"table inet {policy.NFT_TABLE} {{\n"))
        self.assertIn(
            f"chain {policy.NFT_FORWARD_CHAIN} {{\n",
            script,
        )
        self.assertIn(
            f"chain {policy.NFT_INPUT_CHAIN} {{\n",
            script,
        )
        self.assertIn("type filter hook forward priority 0; policy accept;", script)
        self.assertIn("type filter hook input priority 0; policy accept;", script)
        self.assertIn(f'iifname "{policy.EGRESS_BRIDGE}" drop', script)
        replace = policy.nft_script(replace=True)
        self.assertTrue(
            replace.startswith(f"delete table inet {policy.NFT_TABLE}\n")
        )
        self.assertIn(f"table inet {policy.NFT_TABLE} {{", replace)

    def test_local_public_ip_discovery_is_bounded_and_filters_private(self):
        output = (
            b"2: enp42s0    inet 10.0.0.5/24 brd 10.0.0.255 scope global enp42s0\n"
            b"2: enp42s0    inet 93.100.194.40/32 scope global enp42s0\n"
            b"3: docker0    inet 172.17.0.1/16 scope global docker0\n"
        )
        with mock.patch.object(
            network, "run_bounded", return_value=(0, output, b"")
        ):
            self.assertEqual(
                network.discover_local_public_ips(1.0),
                ("93.100.194.40",),
            )
        with mock.patch.object(network, "run_bounded", return_value=None):
            self.assertEqual(network.discover_local_public_ips(1.0), ())
        with mock.patch.object(
            network, "run_bounded", return_value=(0, b"x" * (64 * 1024), b"")
        ):
            self.assertEqual(network.discover_local_public_ips(1.0), ())

    def test_host_route_conflict_check_fails_closed(self):
        expected = ipaddress.IPv4Network(policy.EGRESS_SUBNET)
        header = (
            "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n"
        )
        valid = header + (
            _route_line("eth0", "0.0.0.0", "0.0.0.0")
            + "\n"
            + _route_line("eth0", "172.18.0.0", "255.255.0.0")
            + "\n"
        )
        self.assertFalse(network._route_table_conflicts(valid.encode("ascii"), expected))
        conflict = (
            header
            + _route_line(
                "eth0",
                policy.EGRESS_SUBNET.split("/")[0],
                "255.255.255.0",
            )
            + "\n"
        )
        self.assertTrue(
            network._route_table_conflicts(conflict.encode("ascii"), expected)
        )
        own_route = (
            header
            + _route_line(
                policy.EGRESS_BRIDGE,
                policy.EGRESS_SUBNET.split("/")[0],
                "255.255.255.0",
            )
            + "\n"
        )
        self.assertFalse(
            network._route_table_conflicts(
                own_route.encode("ascii"), expected, policy.EGRESS_BRIDGE
            )
        )
        self.assertTrue(
            network._route_table_conflicts(own_route.encode("ascii"), expected)
        )
        self.assertTrue(network._route_table_conflicts(b"not a route table", expected))
        self.assertFalse(network._route_table_conflicts(header.encode("ascii"), expected))


    def test_egress_operations_require_explicit_nonempty_host_public_ips(self):
        with (
            mock.patch.object(network, "run_bounded") as run_bounded,
            mock.patch.object(network, "_ensure_network") as ensure_network,
            mock.patch.object(network, "_verify_network") as verify_network,
            mock.patch.object(network, "ensure_firewall") as ensure_firewall,
            mock.patch.object(network, "verify_firewall") as verify_firewall,
        ):
            self.assertFalse(
                network.ensure_egress("docker", "nft", 1.0, (), None)
            )
            self.assertFalse(
                network.verify_egress("docker", "nft", 1.0, (), None)
            )
            run_bounded.assert_not_called()
            ensure_network.assert_not_called()
            verify_network.assert_not_called()
            ensure_firewall.assert_not_called()
            verify_firewall.assert_not_called()

    def test_egress_deadline_is_absolute_before_lock_wait(self):
        for operation in (network.ensure_egress, network.verify_egress):
            acquired = threading.Event()

            def hold_lock() -> None:
                with firewall.EGRESS_MUTATION_LOCK:
                    acquired.set()
                    time.sleep(0.12)

            holder = threading.Thread(target=hold_lock)
            holder.start()
            self.assertTrue(acquired.wait(1.0))
            with (
                mock.patch.object(network, "_ensure_network") as ensure_network,
                mock.patch.object(network, "_verify_network") as verify_network,
                mock.patch.object(network, "ensure_firewall") as ensure_firewall,
                mock.patch.object(network, "verify_firewall") as verify_firewall,
            ):
                self.assertFalse(
                    operation(
                        "docker", "nft", 0.03, ("93.100.194.40",), None
                    )
                )
                holder.join(1.0)
                ensure_network.assert_not_called()
                verify_network.assert_not_called()
                ensure_firewall.assert_not_called()
                verify_firewall.assert_not_called()


class NftPolicyParserTests(unittest.TestCase):
    def _document(self, forward_expr, input_expr=None, extra=None):
        if input_expr is None:
            input_expr = [
                {
                    "match": {
                        "op": "==",
                        "left": {"meta": {"key": "iifname"}},
                        "right": policy.EGRESS_BRIDGE,
                    }
                },
                {"drop": None},
            ]
        entries = [
            {"metainfo": {"version": "1.0.9", "json_schema_version": 1}},
            {"table": {"family": "inet", "name": policy.NFT_TABLE, "handle": 1}},
            {
                "chain": {
                    "family": "inet",
                    "table": policy.NFT_TABLE,
                    "name": policy.NFT_FORWARD_CHAIN,
                    "handle": 2,
                    "type": "filter",
                    "hook": "forward",
                    "prio": 0,
                    "policy": "accept",
                }
            },
            {
                "chain": {
                    "family": "inet",
                    "table": policy.NFT_TABLE,
                    "name": policy.NFT_INPUT_CHAIN,
                    "handle": 3,
                    "type": "filter",
                    "hook": "input",
                    "prio": 0,
                    "policy": "accept",
                }
            },
            {
                "rule": {
                    "family": "inet",
                    "table": policy.NFT_TABLE,
                    "chain": policy.NFT_FORWARD_CHAIN,
                    "handle": 4,
                    "expr": forward_expr,
                }
            },
            {
                "rule": {
                    "family": "inet",
                    "table": policy.NFT_TABLE,
                    "chain": policy.NFT_INPUT_CHAIN,
                    "handle": 5,
                    "expr": input_expr,
                }
            },
        ]
        if extra is not None:
            entries.append(extra)
        return json.dumps({"nftables": entries}).encode("utf-8")

    def test_parse_policy_json_supports_nft_expression_variants(self):
        forward_expr = [
            {
                "match": {
                    "op": "==",
                    "left": {"meta": {"key": "iifname"}},
                    "right": policy.EGRESS_BRIDGE,
                }
            },
            {
                "match": {
                    "op": "==",
                    "left": {"payload": {"protocol": "ip", "field": "daddr"}},
                    "right": {"prefix": {"addr": "93.100.194.40", "len": 32}},
                }
            },
            {
                "match": {
                    "op": "==",
                    "left": {"payload": {"protocol": "ip", "field": "protocol"}},
                    "right": 6,
                }
            },
            {
                "match": {
                    "op": "==",
                    "left": {"payload": {"protocol": "tcp", "field": "dport"}},
                    "right": "53",
                }
            },
            {"accept": None},
        ]
        parsed = firewall.parse_policy_json(self._document(forward_expr))
        self.assertEqual(
            parsed,
            policy.NftPolicy(
                forward=(
                    policy.NftRule(
                        iifname=policy.EGRESS_BRIDGE,
                        verdict="accept",
                        ip_daddr=ipaddress.IPv4Network("93.100.194.40/32"),
                        l4proto="tcp",
                        dport=53,
                    ),
                ),
                input=(
                    policy.NftRule(
                        iifname=policy.EGRESS_BRIDGE,
                        verdict="drop",
                    ),
                ),
            ),
        )

    def test_parse_policy_json_rejects_malformed_and_extra_chains(self):
        self.assertIsNone(firewall.parse_policy_json(b"{not-json"))
        self.assertIsNone(firewall.parse_policy_json(b'{"nftables": {}}'))
        forward_expr = [
            {
                "match": {
                    "op": "==",
                    "left": {"meta": {"key": "iifname"}},
                    "right": policy.EGRESS_BRIDGE,
                }
            },
            {"drop": None},
        ]
        self.assertIsNotNone(
            firewall.parse_policy_json(self._document(forward_expr))
        )
        self.assertIsNone(
            firewall.parse_policy_json(
                self._document(forward_expr, extra={"chain": {}})
            )
        )
        self.assertIsNone(
            firewall.parse_policy_json(
                self._document(
                    [
                        {
                            "match": {
                                "op": "==",
                                "left": {"meta": {"key": "iifname"}},
                                "right": policy.EGRESS_BRIDGE,
                            }
                        },
                        {"jump": "other"},
                    ]
                )
            )
        )


if __name__ == "__main__":
    unittest.main()
