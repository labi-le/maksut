"""Marker matching and read-only evidence checks for Telegram E2E memory checks."""

from __future__ import annotations

import base64
import inspect
import json
import re
import subprocess
import threading
from dataclasses import dataclass

REPLAY_MESSAGE_MAX_CHARS = 1_000
DEFAULT_RECENT_MESSAGES = 60
DEFAULT_RECENT_MAX_CHARS = 12_000
MAX_EVIDENCE_BYTES = 4 << 20
EVIDENCE_TIMEOUT_SECS = 30.0
DB_PATH = "/data/maksut.db"
CONTAINER_NAME = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$")
HANDLER_SPAN = re.compile(r"handle_message\{([^}]*)\}")
_CHAT_FIELD = re.compile(r"(?:^|\s)chat_id=(-?\d+)(?:\s|$)")
_MESSAGE_FIELD = re.compile(r"(?:^|\s)message_id=(\d+)(?:\s|$)")


class EvidenceFailed(Exception):
    """Evidence is present but invalid, incomplete, or negative."""


class FixtureInvalidated(EvidenceFailed):
    """The configured fixture marker is already present in replay or memory context."""


class EvidenceUnavailable(Exception):
    """The evidence adapter cannot be reached: an inconclusive skip."""


@dataclass(frozen=True)
class Fixture:
    query: str
    marker: str


@dataclass(frozen=True)
class TurnTrace:
    selected: int


def contains_marker(text: str, marker: str) -> bool:
    needle = marker.strip()
    if not needle:
        return False
    folded = text.casefold()
    target = needle.casefold()
    pattern = re.compile(rf"(?<!\w){re.escape(target)}(?!\w)")
    return pattern.search(folded) is not None


def _format_line(author_name: str, author_id: int, text: str) -> str:
    name = author_name.replace("[owner]", "[ owner ]").replace("\n", " ")
    body = text.replace("[owner]", "[ owner ]").replace("\n", " ")
    return f"{name} [{author_id}]: {body}"


def _compose_media_search_text(
    media_kind: str, message_text: str, description: str
) -> str:
    caption = message_text.strip()
    clean_caption = "" if caption == "[вложение]" else caption
    desc = description.strip()
    if clean_caption and desc:
        return f"{clean_caption} [{media_kind}: {desc}]"
    if desc:
        return f"[{media_kind}: {desc}]"
    if clean_caption:
        return f"{clean_caption} [{media_kind}]"
    return f"[{media_kind}]"


_SCRIPT_HEADER = """import base64
import json
import os
import sqlite3
import sys
import time
import tomllib

REPLAY_MESSAGE_MAX_CHARS = 1000
DEFAULT_RECENT_MESSAGES = 60
DEFAULT_RECENT_MAX_CHARS = 12000
"""

_SCRIPT_BODY = "\n".join(
    inspect.getsource(fn)
    for fn in (
        _format_line,
        _compose_media_search_text,
    )
)

_SCRIPT_MAIN = """
def effective_config():
    path = os.environ.get("MAKSUT_CONFIG") or "config.toml"
    try:
        with open(path, "rb") as handle:
            return tomllib.load(handle)
    except FileNotFoundError:
        return {}
    except Exception:
        raise RuntimeError("config_unreadable")


def effective_memory_limits():
    memory = effective_config().get("memory", {})
    if not isinstance(memory, dict):
        raise RuntimeError("memory_config_invalid")
    recent = memory.get("recent_messages", DEFAULT_RECENT_MESSAGES)
    chars = memory.get("recent_max_chars", DEFAULT_RECENT_MAX_CHARS)
    if isinstance(recent, bool) or not isinstance(recent, int) or not (1 <= recent <= 3000):
        raise RuntimeError("memory_limits_invalid")
    if isinstance(chars, bool) or not isinstance(chars, int) or not (100 <= chars <= 3_000_000):
        raise RuntimeError("memory_limits_invalid")
    return recent, chars


def effective_log_level():
    level = effective_config().get("log", {}).get("level", "info")
    if not isinstance(level, str) or level not in (
        "trace",
        "debug",
        "info",
        "warn",
        "error",
        "off",
    ):
        raise RuntimeError("log_level_invalid")
    return level


def fixture(con, chat_id, marker, deadline):
    if not marker:
        raise RuntimeError("empty_marker")
    _check_deadline(deadline)
    recent_limit, char_budget = effective_memory_limits()
    _check_deadline(deadline)
    self_rows = con.execute(
        "SELECT topic, fact, source_url FROM bot_self_memory LIMIT 5001"
    ).fetchall()
    _check_deadline(deadline)
    if len(self_rows) > 5000:
        raise RuntimeError("self_memory_scan_truncated")
    self_has_marker = any(
        marker.casefold() in ("" if cell is None else str(cell)).casefold()
        for row in self_rows
        for cell in row
    )
    _check_deadline(deadline)
    occurrences = con.execute(
        "SELECT id, message_id, role, flags, compacted_at, trim(text) <> '' "
        "FROM chat_messages WHERE chat_id=? AND instr(text, ?) > 0 "
        "ORDER BY id LIMIT 201",
        (chat_id, marker),
    ).fetchall()
    _check_deadline(deadline)
    if len(occurrences) > 200:
        raise RuntimeError("marker_occurrences_truncated")
    rows = []
    source_ids = []
    for row_id, message_id, role, flags, compacted_at, nonempty in occurrences:
        compacted = compacted_at is not None
        rows.append(
            {
                "id": row_id,
                "message_id": message_id,
                "role": role,
                "flags": flags,
                "compacted": compacted,
            }
        )
        if role == "user" and flags == 0 and nonempty:
            source_ids.append(row_id)
    _check_deadline(deadline)
    replay_rows = con.execute(
        "SELECT m.id, CASE WHEN m.role = 'assistant' THEN 0 ELSE m.author_id END, "
        "m.author_name, m.role, m.text, c.kind, b.description "
        "FROM chat_messages m "
        "LEFT JOIN chat_media c ON c.chat_id = m.chat_id AND c.message_id = m.message_id "
        "LEFT JOIN chat_media_blobs b ON b.sha256 = c.storage_key "
        "WHERE m.chat_id=? AND m.compacted_at IS NULL AND (m.flags & 16)=0 "
        "AND (m.flags = 0 OR (m.flags = 4 AND c.message_id IS NOT NULL)) "
        "AND m.text NOT LIKE '%<tool_call>%' "
        "AND (m.message_id IS NULL OR m.message_id != ?) "
        "ORDER BY m.id DESC LIMIT 200",
        (chat_id, -1),
    ).fetchall()
    _check_deadline(deadline)
    replay_ids = []
    replay_selected = set()
    used_chars = 0
    marker_cf = marker.casefold()
    for row in replay_rows:
        row_id, author_id, author_name, role, text, media_kind, description = row
        desc = "" if description is None else description
        search_text = (
            _compose_media_search_text(media_kind, text, desc)
            if media_kind is not None
            else text
        )
        line = _format_line(author_name, author_id, search_text[:REPLAY_MESSAGE_MAX_CHARS])
        line_chars = len(line)
        if used_chars + line_chars > char_budget and replay_selected:
            break
        used_chars += line_chars
        replay_selected.add(row_id)
        if any(
            marker_cf in ("" if cell is None else str(cell)).casefold()
            for cell in (author_id, author_name, text, media_kind, description)
        ):
            replay_ids.append(row_id)
        if len(replay_selected) >= recent_limit:
            break
    source_ids = [row_id for row_id in source_ids if row_id not in replay_selected]
    source = None
    if len(source_ids) == 1:
        source_row = con.execute(
            "SELECT id, message_id, created_at FROM chat_messages WHERE id=?",
            (source_ids[0],),
        ).fetchone()
        source = {
            "id": source_row[0],
            "message_id": source_row[1],
            "created_at": source_row[2],
        }
    _check_deadline(deadline)
    print(
        json.dumps(
            {
                "marker_in_self_memory": self_has_marker,
                "occurrences": rows,
                "source_ids": source_ids,
                "source": source,
                "replay_eligible_ids": replay_ids,
            }
        )
    )


def probe(con, chat_id, nonce, sent_b64, deadline):
    if not nonce:
        raise RuntimeError("empty_nonce")
    _check_deadline(deadline)
    sent_text = base64.b64decode(sent_b64).decode("utf-8")
    rows = con.execute(
        "SELECT id, chat_id, message_id, author_id, role, flags, compacted_at, "
        "created_at, text FROM chat_messages WHERE chat_id=? AND role='user' "
        "AND instr(text, ?) > 0 AND text = ? ORDER BY id DESC LIMIT 11",
        (chat_id, nonce, sent_text),
    ).fetchall()
    _check_deadline(deadline)
    matches = [
        {
            "id": row_id,
            "chat_id": row_chat,
            "message_id": message_id,
            "author_id": author_id,
            "role": role,
            "flags": flags,
            "compacted": compacted_at is not None,
            "created_at": created_at,
            "text_matches": text == sent_text,
        }
        for (
            row_id,
            row_chat,
            message_id,
            author_id,
            role,
            flags,
            compacted_at,
            created_at,
            text,
        ) in rows
    ]
    print(json.dumps({"matches": matches}))


_TIMED_OUT = False


def _check_deadline(deadline):
    global _TIMED_OUT
    if time.monotonic() >= deadline:
        _TIMED_OUT = True
        raise TimeoutError("deadline_exceeded")


def _progress(deadline):
    global _TIMED_OUT
    if time.monotonic() >= deadline:
        _TIMED_OUT = True
        return 1
    return 0


def main():
    deadline = time.monotonic() + float(sys.argv[1])
    db_path = sys.argv[2]
    op = sys.argv[3]
    args = sys.argv[4:]
    if op == "log_level":
        _check_deadline(deadline)
        print(json.dumps({"level": effective_log_level()}))
        return
    con = sqlite3.connect(
        f"file:{db_path}?mode=ro", uri=True, isolation_level=None, timeout=1.0
    )
    con.set_progress_handler(lambda: _progress(deadline), 1000)
    try:
        con.execute("PRAGMA query_only=ON")
        con.execute("BEGIN")
        _check_deadline(deadline)
        if op == "fixture":
            fixture(con, int(args[0]), args[1], deadline)
        elif op == "probe":
            probe(con, int(args[0]), args[1], args[2], deadline)
        else:
            raise RuntimeError("unknown_op")
        _check_deadline(deadline)
    finally:
        try:
            con.execute("ROLLBACK")
        except Exception:
            pass
        con.close()


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        if _TIMED_OUT or isinstance(exc, TimeoutError):
            print(json.dumps({"error": "deadline_exceeded"}))
        elif isinstance(exc, RuntimeError) and str(exc) in (
            "self_memory_scan_truncated",
            "marker_occurrences_truncated",
            "empty_marker",
            "empty_nonce",
            "unknown_op",
            "config_unreadable",
            "memory_config_invalid",
            "memory_limits_invalid",
            "log_level_invalid",
        ):
            print(json.dumps({"error": str(exc)}))
        else:
            print(json.dumps({"error": type(exc).__name__}))
"""

DB_SCRIPT = _SCRIPT_HEADER + _SCRIPT_BODY + _SCRIPT_MAIN


def _run_bounded(
    argv: list[str],
    *,
    stdin: bytes = b"",
    timeout: float,
    max_bytes: int,
    label: str,
) -> tuple[int, bytes, bytes]:
    try:
        proc = subprocess.Popen(
            argv,
            stdin=subprocess.PIPE if stdin else subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            shell=False,
        )
    except FileNotFoundError as error:
        raise EvidenceUnavailable(f"{label} unavailable") from error
    except OSError as error:
        raise EvidenceUnavailable(f"{label} could not start") from error

    lock = threading.Lock()
    total = 0
    overflow = False
    stdout_chunks: list[bytes] = []
    stderr_chunks: list[bytes] = []

    def reader(stream, sink):
        nonlocal total, overflow
        chunk_size = max(1, min(65536, max_bytes))
        while True:
            chunk = stream.read(chunk_size)
            if not chunk:
                return
            with lock:
                if total + len(chunk) > max_bytes:
                    overflow = True
                    proc.kill()
                    return
                total += len(chunk)
            sink.append(chunk)

    def writer():
        if not stdin:
            return
        try:
            assert proc.stdin is not None
            proc.stdin.write(stdin)
            proc.stdin.close()
        except OSError:
            pass

    threads = [
        threading.Thread(target=reader, args=(proc.stdout, stdout_chunks), daemon=True),
        threading.Thread(target=reader, args=(proc.stderr, stderr_chunks), daemon=True),
        threading.Thread(target=writer, daemon=True),
    ]
    for thread in threads:
        thread.start()

    timed_out = False
    try:
        returncode = proc.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        timed_out = True
        proc.kill()
        returncode = proc.wait()
    for thread in threads:
        thread.join(timeout=2.0)
    for stream in (proc.stdin, proc.stdout, proc.stderr):
        if stream is not None:
            try:
                stream.close()
            except OSError:
                pass

    if overflow:
        raise EvidenceFailed(f"{label} output exceeded {max_bytes} bytes; capture incomplete")
    if timed_out:
        raise EvidenceFailed(f"{label} timed out after {timeout:g}s; capture incomplete")
    return returncode, b"".join(stdout_chunks), b"".join(stderr_chunks)


class DockerEvidence:
    def __init__(
        self,
        container: str,
        *,
        timeout: float = EVIDENCE_TIMEOUT_SECS,
        max_bytes: int = MAX_EVIDENCE_BYTES,
        runner=None,
    ) -> None:
        if not CONTAINER_NAME.fullmatch(container):
            raise EvidenceUnavailable("evidence container name is invalid")
        self.container = container
        self.timeout = timeout
        self.max_bytes = max_bytes
        self._runner = runner or self._default_runner

    def _default_runner(self, argv, stdin, timeout, max_bytes):
        return _run_bounded(
            argv,
            stdin=stdin,
            timeout=timeout,
            max_bytes=max_bytes,
            label="docker evidence",
        )

    def _run(self, argv: list[str], stdin: bytes, label: str) -> tuple[int, bytes, bytes]:
        try:
            return self._runner(argv, stdin, self.timeout, self.max_bytes)
        except (EvidenceFailed, EvidenceUnavailable):
            raise
        except FileNotFoundError as error:
            raise EvidenceUnavailable(f"{label} unavailable") from error

    def _command(self, argv: list[str], stdin: bytes, label: str) -> tuple[bytes, bytes]:
        returncode, stdout, stderr = self._run(argv, stdin, label)
        if returncode != 0:
            lowered = stderr.decode("utf-8", "replace").lower()
            if (
                "no such container" in lowered
                or "cannot connect" in lowered
                or "permission denied" in lowered
                or "not found" in lowered
            ):
                raise EvidenceUnavailable(f"{label} unavailable")
            raise EvidenceFailed(f"{label} exited with code {returncode}")
        return stdout, stderr

    def db_query(self, op: str, *args: str) -> dict:
        internal = max(0.05, self.timeout * 0.9)
        argv = [
            "docker",
            "exec",
            "-i",
            self.container,
            "python3",
            "-",
            f"{internal:g}",
            DB_PATH,
            op,
            *args,
        ]
        stdout, _ = self._command(argv, DB_SCRIPT.encode("utf-8"), "database evidence")
        try:
            payload = json.loads(stdout.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as error:
            raise EvidenceFailed("database evidence returned malformed JSON") from error
        if not isinstance(payload, dict):
            raise EvidenceFailed("database evidence returned a non-object")
        error_name = payload.get("error")
        if error_name:
            if error_name == "deadline_exceeded":
                raise EvidenceFailed("database evidence timed out; query killed")
            if error_name in ("OperationalError", "DatabaseError"):
                raise EvidenceUnavailable("chat database unavailable")
            raise EvidenceFailed(f"database evidence failed: {error_name}")
        return payload

    def log_level(self) -> dict:
        return self.db_query("log_level")

    def fixture(self, chat_id: str, marker: str) -> dict:
        return self.db_query("fixture", str(chat_id), marker)

    def probe(self, chat_id: str, nonce: str, sent_text: str) -> dict:
        encoded = base64.b64encode(sent_text.encode("utf-8")).decode("ascii")
        return self.db_query("probe", str(chat_id), nonce, encoded)

    def logs_since(self, start: int, end: int) -> str:
        argv = [
            "docker",
            "logs",
            self.container,
            "--since",
            str(int(start)),
            "--until",
            str(int(end)),
        ]
        stdout, stderr = self._command(argv, b"", "log evidence")
        for stream in (stdout, stderr):
            if stream and not stream.endswith(b"\n"):
                raise EvidenceFailed("log capture ended mid-line; capture incomplete")
        return (stdout + stderr).decode("utf-8", "replace")


def validate_fixture(data: dict, marker: str) -> dict:
    if data.get("marker_in_self_memory"):
        raise FixtureInvalidated("fixture marker is present in self memory")
    replay_ids = data.get("replay_eligible_ids")
    if not isinstance(replay_ids, list):
        raise EvidenceFailed("fixture evidence has no replay check")
    if replay_ids:
        raise FixtureInvalidated(
            f"fixture marker is replay-eligible in row(s): {', '.join(str(value) for value in replay_ids[:5])}"
        )
    source_ids = data.get("source_ids")
    if not isinstance(source_ids, list) or len(source_ids) != 1:
        count = len(source_ids) if isinstance(source_ids, list) else 0
        raise EvidenceFailed(
            "fixture requires exactly one unflagged non-empty user source row outside replay; "
            f"found {count}"
        )
    source = data.get("source")
    if not isinstance(source, dict) or not isinstance(source.get("id"), int):
        raise EvidenceFailed("fixture source row metadata is missing")
    return source


def validate_probe(data: dict, chat_id: str, _sent_text: str) -> dict:
    matches = data.get("matches")
    if not isinstance(matches, list):
        raise EvidenceFailed("probe evidence has no matches list")
    if not matches:
        raise EvidenceFailed("probe nonce was not found in chat_messages")
    if len(matches) != 1:
        raise EvidenceFailed(f"probe nonce is ambiguous: {len(matches)} rows")
    match = matches[0]
    if str(match.get("chat_id")) != str(chat_id):
        raise EvidenceFailed("probe nonce row belongs to another chat")
    if match.get("role") != "user" or match.get("flags") != 0:
        raise EvidenceFailed("probe nonce row is not an unflagged user message")
    if match.get("compacted") is not False:
        raise EvidenceFailed("probe nonce row is already compacted")
    if not isinstance(match.get("message_id"), int):
        raise EvidenceFailed("probe nonce row has no Bot API message id")
    if match.get("text_matches") is not True:
        raise EvidenceFailed("probe nonce row raw text does not match the sent message")
    return match


def analyze_turn_logs(log_text: str, chat_id: str, message_id: int) -> TurnTrace:
    if not log_text:
        raise EvidenceFailed("log capture is empty; terminal trace is missing")
    lines = log_text.splitlines()
    matching = []
    for line in lines:
        span = HANDLER_SPAN.search(line)
        if not span:
            continue
        fields = span.group(1)
        chat_match = _CHAT_FIELD.search(fields)
        message_match = _MESSAGE_FIELD.search(fields)
        if not chat_match or not message_match:
            continue
        if chat_match.group(1) == str(chat_id) and int(message_match.group(1)) == int(message_id):
            matching.append(line)
    if not matching:
        raise EvidenceFailed(
            f"no handler span logs for chat_id={chat_id} message_id={message_id}"
        )
    terminals = [line for line in matching if "chat turn finished" in line]
    if not terminals:
        raise EvidenceFailed("terminal chat turn finished trace is missing")
    if len(terminals) != 1:
        raise EvidenceFailed("terminal chat turn finished trace is ambiguous")
    if not re.search(r'outcome\s*=\s*"?ok"?', terminals[0]):
        raise EvidenceFailed("terminal chat turn did not finish with outcome ok")
    recalls = [
        line
        for line in matching
        if "proactive recall " in line
        and any(word in line for word in ("finished", "degraded", "skipped"))
    ]
    if not recalls:
        raise EvidenceFailed("proactive recall trace is missing for the turn")
    if len(recalls) != 1:
        raise EvidenceFailed("proactive recall trace is ambiguous")
    recall = recalls[0]
    if "proactive recall finished" not in recall or not re.search(
        r'reason\s*=\s*"?hit"?', recall
    ):
        raise EvidenceFailed("proactive recall did not record a hit for the turn")
    selected_match = re.search(r"selected=(\d+)", recall)
    if not selected_match or int(selected_match.group(1)) <= 0:
        raise EvidenceFailed("proactive recall hit selected no rows")
    tools = [line for line in matching if "tool finished" in line or "run_tool_call{" in line]
    if tools:
        names = sorted(
            {
                match.group(1)
                for line in tools
                for match in [re.search(r"\btool=([A-Za-z0-9_]+)", line)]
                if match
            }
        )
        detail = ", ".join(names) if names else "run_tool_call"
        raise EvidenceFailed(f"tool contribution present in turn: {detail}")
    return TurnTrace(selected=int(selected_match.group(1)))
