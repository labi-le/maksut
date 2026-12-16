import pathlib
import sys
import tempfile
import unittest

TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import python_sandbox_policy as policy
import python_sandbox_resolv as resolv


class ResolvConfTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.tmp.name)
        self.path = self.root / "resolv.conf"

    def tearDown(self):
        self.tmp.cleanup()

    def test_content_is_single_bounded_router_resolver(self):
        self.assertEqual(policy.DNS_SERVER, "192.168.1.1")
        self.assertEqual(policy.DEFAULT_DNS_SERVERS, ("192.168.1.1",))
        self.assertEqual(
            resolv.RESOLV_CONF_CONTENT,
            b"nameserver 192.168.1.1\noptions edns0 trust-ad\n",
        )
        self.assertLessEqual(
            len(resolv.RESOLV_CONF_CONTENT), resolv.RESOLV_CONF_MAX_BYTES
        )
        self.assertNotIn(b"search", resolv.RESOLV_CONF_CONTENT)
        self.assertEqual(
            resolv.RESOLV_CONF_CONTENT.count(b"nameserver"), 1
        )

    def test_ensure_creates_exact_0444_file_and_is_idempotent(self):
        self.assertFalse(resolv.verify_resolv_conf(self.path))
        self.assertTrue(resolv.ensure_resolv_conf(self.path))
        self.assertTrue(resolv.verify_resolv_conf(self.path))
        self.assertEqual(self.path.read_bytes(), resolv.RESOLV_CONF_CONTENT)
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o444)
        inode = self.path.stat().st_ino
        self.assertTrue(resolv.ensure_resolv_conf(self.path))
        self.assertEqual(self.path.stat().st_ino, inode)
        self.assertEqual(
            list(self.root.glob(".resolv.conf.*.tmp")),
            [],
        )

    def test_wrong_mode_or_content_is_repaired_atomically(self):
        self.assertTrue(resolv.ensure_resolv_conf(self.path))
        self.path.chmod(0o644)
        self.path.write_text("nameserver 1.1.1.1\nsearch lan\n")
        self.assertFalse(resolv.verify_resolv_conf(self.path))
        self.assertTrue(resolv.ensure_resolv_conf(self.path))
        self.assertTrue(resolv.verify_resolv_conf(self.path))
        self.assertEqual(self.path.read_bytes(), resolv.RESOLV_CONF_CONTENT)
        self.assertEqual(self.path.stat().st_mode & 0o777, 0o444)

    def test_verify_rejects_symlink_directory_and_oversize(self):
        target = self.root / "other"
        target.write_bytes(resolv.RESOLV_CONF_CONTENT)
        target.chmod(0o444)
        self.path.symlink_to(target)
        self.assertFalse(resolv.verify_resolv_conf(self.path))
        self.assertTrue(resolv.ensure_resolv_conf(self.path))
        self.assertFalse(self.path.is_symlink())
        self.assertTrue(resolv.verify_resolv_conf(self.path))

        directory = self.root / "directory"
        directory.mkdir()
        self.assertFalse(resolv.verify_resolv_conf(directory))
        self.assertFalse(resolv.ensure_resolv_conf(directory))

        oversize = self.root / "oversize"
        oversize.write_bytes(b"x" * (resolv.RESOLV_CONF_MAX_BYTES + 1))
        oversize.chmod(0o444)
        self.assertFalse(resolv.verify_resolv_conf(oversize))
        self.assertTrue(resolv.ensure_resolv_conf(oversize))
        self.assertTrue(resolv.verify_resolv_conf(oversize))

    def test_missing_parent_fails_closed(self):
        missing = self.root / "missing" / "resolv.conf"
        self.assertFalse(resolv.ensure_resolv_conf(missing))
        self.assertFalse(resolv.verify_resolv_conf(missing))


if __name__ == "__main__":
    unittest.main()
