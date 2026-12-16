"""Supervisor-owned resolv.conf for public-egress Python sandbox calls.

The only host mount allowed into a public-egress sandbox container is this
bounded regular file at `/etc/resolv.conf`, read-only. It always contains the
single router resolver `192.168.1.1` and fixed bounded options; no search
domain or Docker embedded resolver is used. Creation and verification fail
closed on any permission, ownership, symlink, size or content drift.
"""
from __future__ import annotations

import os
import stat
import uuid
from pathlib import Path

from python_sandbox_policy import DNS_SERVER

RESOLV_CONF_MAX_BYTES = 256
RESOLV_CONF_CONTENT = (
    f"nameserver {DNS_SERVER}\noptions edns0 trust-ad\n".encode("ascii")
)


def _verify_file(path: Path) -> bool:
    try:
        info = os.lstat(path)
    except OSError:
        return False
    if not stat.S_ISREG(info.st_mode):
        return False
    if stat.S_IMODE(info.st_mode) != 0o444:
        return False
    if info.st_uid != os.geteuid():
        return False
    if info.st_size > RESOLV_CONF_MAX_BYTES:
        return False
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
        with os.fdopen(fd, "rb") as handle:
            data = handle.read(RESOLV_CONF_MAX_BYTES + 1)
    except OSError:
        return False
    return len(data) <= RESOLV_CONF_MAX_BYTES and data == RESOLV_CONF_CONTENT


def verify_resolv_conf(path: Path) -> bool:
    """True only for the exact bounded regular 0444 resolver file."""
    return _verify_file(path)


def ensure_resolv_conf(path: Path) -> bool:
    """Atomically creates or repairs the supervisor-owned resolver file."""
    if len(RESOLV_CONF_CONTENT) > RESOLV_CONF_MAX_BYTES:
        return False
    if _verify_file(path):
        return True
    if not path.parent.is_dir():
        return False
    temp_path = path.parent / (
        f".resolv.conf.{os.getpid()}.{uuid.uuid4().hex}.tmp"
    )
    fd = -1
    try:
        fd = os.open(
            temp_path,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
            0o600,
        )
        with os.fdopen(fd, "wb") as handle:
            fd = -1
            handle.write(RESOLV_CONF_CONTENT)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(temp_path, 0o444)
        os.replace(temp_path, path)
    except OSError:
        return False
    finally:
        if fd >= 0:
            try:
                os.close(fd)
            except OSError:
                pass
        try:
            temp_path.unlink()
        except OSError:
            pass
    return verify_resolv_conf(path)
