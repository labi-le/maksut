#!/usr/bin/env python3
"""Read-only wrapper that runs user code and exports bounded `/tmp/out` files.

The image runs this as `python3 -I -B /opt/maksut/runner.py`. User code runs in
a child `python3 -I -B -` with the same standard streams. Only a clean child
exit triggers an artifact frame; bytes in `/tmp/out` are untrusted and are
re-validated by the host supervisor before reaching the bot.
"""
from __future__ import annotations

import base64
import json
import os
import stat
import subprocess
import sys
import unicodedata

OUT_DIR = "/tmp/out"
MARKER = b"__MAKSUT_ARTIFACTS_V1__:"
CHILD_COMMAND = ("python3", "-I", "-B", "-")
MAX_FILES = 3
MAX_FILE_BYTES = 4 * 1024 * 1024
MAX_TOTAL_BYTES = 6 * 1024 * 1024
MAX_NAME_CHARS = 80
ALLOWED_EXTENSIONS = frozenset(
    {
        "png",
        "jpg",
        "jpeg",
        "webp",
        "gif",
        "pdf",
        "csv",
        "txt",
        "json",
        "svg",
        "xlsx",
        "docx",
        "zip",
    }
)


def _read_regular(name: str, dir_fd: int, limit: int) -> bytes | None:
    """Reads one non-symlink regular file within `limit` bytes from `dir_fd`."""
    if limit < 0:
        return None
    try:
        info = os.stat(name, dir_fd=dir_fd, follow_symlinks=False)
    except OSError:
        return None
    if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
        return None
    flags = os.O_RDONLY
    for flag_name in ("O_NOFOLLOW", "O_CLOEXEC", "O_NONBLOCK"):
        flags |= getattr(os, flag_name, 0)
    try:
        fd = os.open(name, flags, dir_fd=dir_fd)
    except OSError:
        return None
    try:
        opened = os.fstat(fd)
        if not stat.S_ISREG(opened.st_mode) or opened.st_size > limit:
            return None
        chunks: list[bytes] = []
        total = 0
        while total <= limit:
            chunk = os.read(fd, min(65536, limit + 1 - total))
            if not chunk:
                break
            chunks.append(chunk)
            total += len(chunk)
        if total > limit:
            return None
        return b"".join(chunks)
    except OSError:
        return None
    finally:
        os.close(fd)


def _allowed_name(name: str) -> bool:
    if not name or len(name) > MAX_NAME_CHARS or name != name.strip():
        return False
    if "/" in name or "\\" in name or ".." in name:
        return False
    for ch in name:
        if unicodedata.category(ch) in ("Cc", "Cf", "Cs"):
            return False
    if "." not in name:
        return False
    stem, extension = name.rsplit(".", 1)
    if not stem or all(ch in ". _" for ch in stem):
        return False
    return extension.lower() in ALLOWED_EXTENSIONS


def collect_artifacts(out_dir: str = OUT_DIR) -> list[dict[str, str]]:
    """Collects sorted, bounded, non-symlink artifacts from non-symlink `out_dir`."""
    dir_flags = os.O_RDONLY
    for flag_name in ("O_DIRECTORY", "O_NOFOLLOW", "O_CLOEXEC"):
        dir_flags |= getattr(os, flag_name, 0)
    try:
        dir_fd = os.open(out_dir, dir_flags)
    except OSError:
        return []
    try:
        try:
            names = sorted(os.listdir(dir_fd))
        except OSError:
            return []
        files: list[dict[str, str]] = []
        total = 0
        for name in names:
            if len(files) >= MAX_FILES:
                break
            if not _allowed_name(name):
                continue
            limit = min(MAX_FILE_BYTES, MAX_TOTAL_BYTES - total)
            data = _read_regular(name, dir_fd, limit)
            if data is None:
                continue
            total += len(data)
            files.append(
                {
                    "name": name,
                    "data_b64": base64.b64encode(data).decode("ascii"),
                }
            )
        return files
    finally:
        os.close(dir_fd)


def encode_frame(files: list[dict[str, str]]) -> bytes:
    if not files:
        return b""
    document = json.dumps({"files": files}, ensure_ascii=True, separators=(",", ":"))
    return b"\n" + MARKER + document.encode("ascii") + b"\n"


def emit_artifacts(files: list[dict[str, str]]) -> None:
    frame = encode_frame(files)
    if not frame:
        return
    sys.stdout.buffer.write(frame)
    sys.stdout.buffer.flush()


def main(out_dir: str = OUT_DIR) -> int:
    os.makedirs(out_dir, exist_ok=True)
    os.environ["MAKSUT_OUT_DIR"] = out_dir
    child = subprocess.run(list(CHILD_COMMAND), check=False)
    if child.returncode != 0:
        return child.returncode
    emit_artifacts(collect_artifacts(out_dir))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
