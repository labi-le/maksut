import ipaddress
import pathlib
import sys
import unittest

TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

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
        self.assertEqual(
            flags[1:],
            tuple(f"--dns={server}" for server in policy.DEFAULT_DNS_SERVERS),
        )
        self.assertTrue(all(f"--dns={server}" in flags for server in policy.DEFAULT_DNS_SERVERS))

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

    def _action(self, rules, destination, protocol, dport):
        address = ipaddress.IPv4Address(destination)
        for rule in rules:
            tokens = list(rule)
            if "--dport" in tokens and tokens[tokens.index("--dport") + 1] != str(dport):
                continue
            if "-p" in tokens and tokens[tokens.index("-p") + 1] != protocol:
                continue
            if "-d" in tokens:
                network = ipaddress.IPv4Network(
                    tokens[tokens.index("-d") + 1], strict=False
                )
                if address not in network:
                    continue
            return tokens[tokens.index("-j") + 1]
        return "DROP"

    def test_forward_rules_deny_private_host_and_special_before_allow(self):
        rules = policy.forward_rules()
        self.assertEqual(rules[-1], ("-j", "DROP"))
        self.assertEqual(
            self._action(rules, "93.184.216.34", "tcp", 443), "ACCEPT"
        )
        self.assertEqual(
            self._action(rules, "93.184.216.34", "udp", 443), "ACCEPT"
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
                self._action(rules, blocked, "tcp", 443), "DROP", blocked
            )
            self.assertEqual(
                self._action(rules, blocked, "udp", 53), "DROP", blocked
            )
        self.assertEqual(
            self._action(rules, "93.184.216.34", "icmp", 0), "DROP"
        )

    def test_dns_allowlist_is_exact_and_public_only(self):
        rules = policy.forward_rules()
        for server in policy.DEFAULT_DNS_SERVERS:
            self.assertEqual(self._action(rules, server, "udp", 53), "ACCEPT")
            self.assertEqual(self._action(rules, server, "tcp", 53), "ACCEPT")
            self.assertEqual(self._action(rules, server, "udp", 443), "ACCEPT")
        # Port 53 to any other public IPv4 is dropped even though other ports work.
        self.assertEqual(self._action(rules, "9.9.9.9", "udp", 53), "DROP")
        self.assertEqual(self._action(rules, "9.9.9.9", "tcp", 53), "DROP")
        self.assertEqual(self._action(rules, "9.9.9.9", "tcp", 443), "ACCEPT")

    def test_dns_validation_rejects_private_and_duplicates(self):
        self.assertEqual(
            policy.validate_dns_servers(("1.1.1.1", "8.8.8.8")),
            ("1.1.1.1", "8.8.8.8"),
        )
        for bad in (
            (),
            ("192.168.1.1",),
            ("100.64.0.1",),
            ("127.0.0.1",),
            ("169.254.169.254",),
            ("224.0.0.1",),
            ("1.1.1.1", "1.1.1.1"),
            ("dns.example.com",),
            ("1.1.1.1 ",),
        ):
            with self.assertRaises(ValueError, msg=bad):
                policy.validate_dns_servers(bad)

    def test_fixed_policy_and_input_denies(self):
        policy.validate_fixed_policy()
        self.assertEqual(policy.input_rules(), (("-j", "DROP"),))
        self.assertEqual(policy.deny_rules(), (("-j", "DROP"),))
        self.assertEqual(
            policy.jump_spec(policy.EGRESS_BRIDGE, policy.FORWARD_CHAIN),
            ("-i", policy.EGRESS_BRIDGE, "-j", policy.FORWARD_CHAIN),
        )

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


if __name__ == "__main__":
    unittest.main()
