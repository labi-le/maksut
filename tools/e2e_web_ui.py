#!/usr/bin/env python3
"""Drive the owner web panel in headless Chromium against a hermetic mock server."""
from __future__ import annotations

import argparse
import base64
import copy
import hashlib
import json
import os
import re
import secrets
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zlib
from dataclasses import dataclass
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WEB_ASSETS = ROOT / "src" / "web_assets"
CHROME_ENV = "CHROME"
REQUIRE_ENV = "MAKSUT_E2E_REQUIRE"
CHROMIUM_CANDIDATES = ("chromium", "chromium-browser", "google-chrome")
SESSION_COOKIE = "maksut_web"
TEST_PASSWORD = "password-for-tests"

CSP = (
    "default-src 'none'; script-src 'self'; style-src 'self'; "
    "connect-src 'self'; img-src 'self' data:; media-src 'self'; "
    "base-uri 'none'; form-action 'none'; frame-ancestors 'self'"
)
ASSET_HEADERS = {
    "Content-Security-Policy": CSP,
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "no-referrer",
    "Cache-Control": "no-store",
}
ASSET_ROUTES = {
    "/": ("index.html", "text/html; charset=utf-8"),
    "/app.js": ("app.js", "text/javascript; charset=utf-8"),
    "/common.js": ("common.js", "text/javascript; charset=utf-8"),
    "/memory.js": ("memory.js", "text/javascript; charset=utf-8"),
    "/config.js": ("config.js", "text/javascript; charset=utf-8"),
    "/chats.js": ("chats.js", "text/javascript; charset=utf-8"),
    "/tasks.js": ("tasks.js", "text/javascript; charset=utf-8"),
    "/chat-view.js": ("chat-view.js", "text/javascript; charset=utf-8"),
    "/chat-messages.js": ("chat-messages.js", "text/javascript; charset=utf-8"),
    "/chat-message-row.js": ("chat-message-row.js", "text/javascript; charset=utf-8"),
    "/message-text.js": ("message-text.js", "text/javascript; charset=utf-8"),
    "/media-lightbox.js": ("media-lightbox.js", "text/javascript; charset=utf-8"),
    "/style.css": ("style.css", "text/css; charset=utf-8"),
}
FAVICON_ROUTE = "/favicon.ico"

CHECK_NAMES = (
    "auth-401",
    "tabs-and-a11y",
    "spend-widget",
    "config-dirty-filter",
    "tasks-collapse",
    "chats-race",
    "chats-honest-memory",
    "chats-pagination",
    "lightbox-and-light",
    "console-clean",
)


def _tiny_png() -> bytes:
    def chunk(kind: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(kind + data) & 0xFFFFFFFF
        return struct.pack("!I", len(data)) + kind + data + struct.pack("!I", crc)

    header = struct.pack("!IIBBBBB", 1, 1, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(b"\x00\xff\x00\x00"))
        + chunk(b"IEND", b"")
    )


TINY_PNG = _tiny_png()


class Unavailable(Exception):
    """Chromium cannot be launched on this host."""


class CheckFailed(Exception):
    """One deterministic browser check failed."""


class CdpError(Exception):
    """The DevTools protocol connection failed."""


@dataclass(frozen=True)
class Result:
    name: str
    status: str
    detail: str


@dataclass(frozen=True)
class WsFrame:
    fin: bool
    opcode: int
    payload: bytes
    end: int


OP_CONT = 0x0
OP_TEXT = 0x1
OP_BINARY = 0x2
OP_CLOSE = 0x8
OP_PING = 0x9
OP_PONG = 0xA


class IncompleteFrame(Exception):
    """The buffer does not yet hold a complete WebSocket frame."""


def _mask_payload(payload: bytes, key: bytes) -> bytes:
    return bytes(byte ^ key[index % 4] for index, byte in enumerate(payload))


def encode_frame(
    payload: bytes | str,
    opcode: int = OP_TEXT,
    *,
    mask: bool = True,
    fin: bool = True,
    mask_key: bytes | None = None,
) -> bytes:
    data = payload.encode("utf-8") if isinstance(payload, str) else bytes(payload)
    header = bytearray([(0x80 if fin else 0) | opcode])
    mask_bit = 0x80 if mask else 0
    if len(data) < 126:
        header.append(mask_bit | len(data))
    elif len(data) < 65536:
        header.append(mask_bit | 126)
        header.extend(struct.pack("!H", len(data)))
    else:
        header.append(mask_bit | 127)
        header.extend(struct.pack("!Q", len(data)))
    if mask:
        key = mask_key or os.urandom(4)
        if len(key) != 4:
            raise ValueError("mask_key must be four bytes")
        header.extend(key)
        data = _mask_payload(data, key)
    return bytes(header) + data


def decode_frame(data: bytes, offset: int = 0) -> WsFrame:
    if len(data) - offset < 2:
        raise IncompleteFrame("short frame header")
    first, second = data[offset], data[offset + 1]
    fin = bool(first & 0x80)
    opcode = first & 0x0F
    masked = bool(second & 0x80)
    length = second & 0x7F
    pos = offset + 2
    if length == 126:
        if len(data) < pos + 2:
            raise IncompleteFrame("short 16-bit length")
        length = struct.unpack("!H", data[pos:pos + 2])[0]
        pos += 2
    elif length == 127:
        if len(data) < pos + 8:
            raise IncompleteFrame("short 64-bit length")
        length = struct.unpack("!Q", data[pos:pos + 8])[0]
        pos += 8
    key = b""
    if masked:
        if len(data) < pos + 4:
            raise IncompleteFrame("short mask key")
        key = data[pos:pos + 4]
        pos += 4
    if len(data) < pos + length:
        raise IncompleteFrame("short payload")
    payload = data[pos:pos + length]
    if masked:
        payload = _mask_payload(payload, key)
    return WsFrame(fin=fin, opcode=opcode, payload=payload, end=pos + length)


class WebSocket:
    def __init__(self, url: str, timeout: float = 15.0):
        parsed = urllib.parse.urlsplit(url)
        if parsed.scheme != "ws":
            raise ValueError(f"unsupported websocket scheme: {parsed.scheme}")
        host = parsed.hostname or "127.0.0.1"
        port = parsed.port or 80
        path = parsed.path or "/"
        if parsed.query:
            path += "?" + parsed.query
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        self.timeout = timeout
        self.buffer = bytearray()
        self.closed = False
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        request = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            "Upgrade: websocket\r\n"
            "Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            "Sec-WebSocket-Version: 13\r\n\r\n"
        )
        self.sock.sendall(request.encode("ascii"))
        raw = bytearray()
        while b"\r\n\r\n" not in raw:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise CdpError("websocket handshake closed the socket")
            raw.extend(chunk)
            if len(raw) > 65536:
                raise CdpError("websocket handshake response is too large")
        head, _, rest = bytes(raw).partition(b"\r\n\r\n")
        lines = head.decode("iso-8859-1").split("\r\n")
        if len(lines[0].split()) < 2 or lines[0].split()[1] != "101":
            raise CdpError(f"websocket handshake failed: {lines[0]}")
        expected = base64.b64encode(
            hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode("ascii")).digest()
        ).decode("ascii")
        accept = None
        for line in lines[1:]:
            name, _, value = line.partition(":")
            if name.strip().lower() == "sec-websocket-accept":
                accept = value.strip()
        if accept != expected:
            raise CdpError("websocket accept key mismatch")
        self.buffer.extend(rest)

    def send(self, text: str) -> None:
        self.sock.sendall(encode_frame(text, OP_TEXT, mask=True))

    def _read_more(self, remaining: float) -> None:
        if remaining <= 0:
            raise TimeoutError("websocket read timed out")
        self.sock.settimeout(remaining)
        data = self.sock.recv(65536)
        if not data:
            self.closed = True
            raise EOFError("websocket closed")
        self.buffer.extend(data)

    def recv(self, timeout: float | None = None) -> str:
        deadline = time.monotonic() + (self.timeout if timeout is None else timeout)
        fragments = bytearray()
        active_opcode: int | None = None
        while True:
            try:
                frame = decode_frame(self.buffer)
            except IncompleteFrame:
                self._read_more(deadline - time.monotonic())
                continue
            del self.buffer[:frame.end]
            if frame.opcode == OP_PING:
                self.sock.sendall(encode_frame(frame.payload, OP_PONG, mask=True))
                continue
            if frame.opcode == OP_PONG:
                continue
            if frame.opcode == OP_CLOSE:
                self.closed = True
                try:
                    self.sock.sendall(encode_frame(b"", OP_CLOSE, mask=True))
                except OSError:
                    pass
                raise EOFError("websocket closed")
            if frame.opcode in (OP_TEXT, OP_BINARY):
                if active_opcode is not None:
                    raise CdpError("unexpected websocket data frame")
                active_opcode = frame.opcode
                fragments = bytearray(frame.payload)
            elif frame.opcode == OP_CONT:
                if active_opcode is None:
                    raise CdpError("unexpected websocket continuation")
                fragments.extend(frame.payload)
            else:
                raise CdpError(f"unsupported websocket opcode: {frame.opcode}")
            if frame.fin:
                return bytes(fragments).decode("utf-8")

    def close(self) -> None:
        if self.closed:
            return
        self.closed = True
        try:
            self.sock.sendall(encode_frame(b"", OP_CLOSE, mask=True))
        except OSError:
            pass
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.sock.close()


class Cdp:
    def __init__(self, ws_url: str):
        self.ws = WebSocket(ws_url)
        self.next_id = 0
        self.listeners = []

    def add_listener(self, listener) -> None:
        self.listeners.append(listener)

    def _dispatch(self, message: dict) -> None:
        if "method" not in message:
            return
        method = message["method"]
        params = message.get("params") or {}
        session_id = message.get("sessionId")
        for listener in self.listeners:
            listener(method, params, session_id)

    def send(
        self,
        method: str,
        params: dict | None = None,
        *,
        session_id: str | None = None,
        timeout: float = 20.0,
    ) -> dict:
        self.next_id += 1
        message = {"id": self.next_id, "method": method, "params": params or {}}
        if session_id:
            message["sessionId"] = session_id
        self.ws.send(json.dumps(message))
        deadline = time.monotonic() + timeout
        while True:
            raw = self.ws.recv(max(0.01, deadline - time.monotonic()))
            data = json.loads(raw)
            if "method" in data:
                self._dispatch(data)
                continue
            if data.get("id") != message["id"]:
                continue
            if "error" in data:
                raise CdpError(f"{method}: {data['error'].get('message', data['error'])}")
            return data.get("result") or {}

    def pump(self, timeout: float = 0.05) -> bool:
        try:
            raw = self.ws.recv(timeout)
        except (TimeoutError, EOFError):
            return False
        data = json.loads(raw)
        if "method" in data:
            self._dispatch(data)
        return True

    def close(self) -> None:
        self.ws.close()


def _default_config_sections() -> list[dict]:
    def key(name, label, kind, value, default):
        return {
            "key": name,
            "label": label,
            "kind": kind,
            "value": value,
            "active": value,
            "default": default,
            "env": None,
            "env_shadowed": False,
            "restart_required": True,
            "secret": False,
        }

    return [
        {
            "section": "log",
            "title": "Логи",
            "keys": [key("log.level", "Уровень логов", "string", "debug", "info")],
        },
        {
            "section": "chat",
            "title": "Чат",
            "keys": [
                key(
                    "chat.reply_max_chars",
                    "Максимальная длина ответа",
                    "int",
                    4000,
                    2000,
                ),
                key(
                    "chat.rich_messages",
                    "Форматировать богатыми сообщениями",
                    "bool",
                    True,
                    True,
                ),
            ],
        },
    ]


def _default_memory_rows() -> list[dict]:
    return [
        {
            "topic": "дом",
            "fact": "Кот живёт на кухне",
            "source_url": "",
            "updated_at": 1700000000,
        },
        {
            "topic": "работа",
            "fact": "Деплой по пятницам",
            "source_url": "https://example.com/deploy#L1",
            "updated_at": 1700000100,
        },
    ]


def _message(
    message_id,
    author_id,
    author_name,
    role,
    text,
    created_at,
    media=None,
    *,
    flags=0,
    compacted=False,
):
    return {
        "id": message_id,
        "author_id": author_id,
        "author_name": author_name,
        "role": role,
        "text": text,
        "flags": flags,
        "forgotten": bool(flags & 16),
        "compacted": compacted,
        "created_at": created_at,
        "compacted_at": 1700000000 if compacted else None,
        "media": media,
    }


def _default_chat_memories() -> dict[int, dict]:
    caption_media = {
        "kind": "photo",
        "mime": "image/png",
        "description": "Фото с подписью",
        "bytes": len(TINY_PNG),
        "available": True,
    }
    plain_media = {
        "kind": "photo",
        "mime": "image/png",
        "description": "",
        "bytes": len(TINY_PNG),
        "available": True,
    }
    return {
        1001: {
            "messages": [
                _message(101, 1, "Владелец", "user", "Посмотри фото", 1700000100),
                _message(
                    102,
                    0,
                    "Максут",
                    "assistant",
                    "[вложение]",
                    1700000102,
                    caption_media,
                ),
                _message(
                    103,
                    0,
                    "Максут",
                    "assistant",
                    "[вложение]",
                    1700000103,
                    plain_media,
                ),
            ],
        },
        1002: {
            "messages": [
                _message(201, 1, "Владелец", "user", "Привет из чата B", 1700000200),
                _message(
                    202,
                    1,
                    "Владелец",
                    "user",
                    "Старое сообщение вне контекста",
                    1700000100,
                    compacted=True,
                ),
                _message(
                    203,
                    1,
                    "Владелец",
                    "user",
                    "Забытое сообщение",
                    1700000050,
                    flags=16,
                    compacted=True,
                ),
            ],
        },
    }


def _default_chats() -> list[dict]:
    return [
        {
            "chat_id": 1001,
            "title": "Чат A",
            "kind": "private",
            "enabled": None,
            "router_mode": "off",
            "router_min_confidence": 0.6,
            "messages_total": 3,
            "messages_active": 3,
            "scheduled_tasks": 1,
        },
        {
            "chat_id": 1002,
            "title": "Чат B",
            "kind": "group",
            "enabled": True,
            "router_mode": "jev",
            "router_min_confidence": 0.7,
            "messages_total": 3,
            "messages_active": 1,
            "scheduled_tasks": 0,
        },
    ]


def _default_task_defaults() -> dict:
    return {
        "min_interval_minutes": 10,
        "max_tasks_per_chat": 5,
        "max_prompt_chars": 1000,
        "task_spend_cap_usd": 0.5,
        "chat_spend_cap_usd": 2.0,
        "history_limit": 50,
    }


def _default_tasks() -> list[dict]:
    return [
        {
            "id": 7,
            "chat_id": 1001,
            "author_id": 1,
            "prompt": "Проверить почту",
            "cron_expr": "0 10 * * *",
            "enabled": True,
            "approval_status": "approved",
            "spend_cap_usd": 0.5,
            "spend_cap_microdollars": 500000,
            "spent_today_usd": 0.0,
            "spent_today_microdollars": 0,
            "created_at": 1700000000,
            "approved_at": 1700000000,
            "last_run_at": None,
            "next_run_at": 1700010000,
            "next_runs": [1700010000, 1700096400],
            "last_run": None,
        }
    ]


def _default_usage() -> dict:
    return {
        "day_usd": 1.25,
        "day_microdollars": 1250000,
        "day_requests": 3,
        "week_usd": 4.5,
        "week_microdollars": 4500000,
        "week_requests": 9,
    }


def _session_cookie(token: str) -> str:
    return (
        f"{SESSION_COOKIE}={token}; HttpOnly; Path=/; SameSite=Strict; "
        f"Max-Age={30 * 24 * 3600}"
    )


def _cleared_cookie() -> str:
    return f"{SESSION_COOKIE}=; HttpOnly; Path=/; SameSite=Strict; Max-Age=0"


class MockServer:
    def __init__(self):
        self.lock = threading.RLock()
        self.reset()
        self.port = 0
        self.base_url = ""
        self._httpd: ThreadingHTTPServer | None = None
        self._thread: threading.Thread | None = None

    def reset(self) -> None:
        with self.lock:
            self.configured = True
            self.password = TEST_PASSWORD
            self.sessions: set[str] = set()
            self.memory_rows = _default_memory_rows()
            self.config_sections = _default_config_sections()
            self.chats = _default_chats()
            self.chat_memories = _default_chat_memories()
            self.usage = _default_usage()
            self.task_defaults = _default_task_defaults()
            self.tasks = _default_tasks()
            self.task_runs: dict[int, list[dict]] = {7: []}
            self.next_task_id = 8
            self.next_run_id = 1
            self.chat_memory_delays: dict[int, float] = {}
            self.chat_memory_started: list[int] = []
            self.chat_memory_completed: list[int] = []
            self.forced_401_delays: dict[str, float] = {}
            self.forced_401_completed: list[str] = []
            self.requests: list[tuple[str, str]] = []

    def start(self) -> None:
        httpd = MockHTTPServer(("127.0.0.1", 0), MockHandler, self)
        self._httpd = httpd
        self.port = httpd.server_address[1]
        self.base_url = f"http://127.0.0.1:{self.port}/"
        self._thread = threading.Thread(
            target=httpd.serve_forever,
            kwargs={"poll_interval": 0.05},
            daemon=True,
        )
        self._thread.start()

    def close(self) -> None:
        if self._httpd is not None:
            self._httpd.shutdown()
            self._httpd.server_close()
            self._httpd = None
        if self._thread is not None:
            self._thread.join(timeout=2)
            self._thread = None

    def __enter__(self):
        self.start()
        return self

    def __exit__(self, exc_type, exc, tb):
        self.close()

    def issue_session(self) -> str:
        token = secrets.token_hex(32)
        with self.lock:
            self.sessions.add(token)
        return token

    def session_valid(self, token: str | None) -> bool:
        return bool(token) and token in self.sessions

    def schedule_chat_memory_delays(self, delays: dict[int, float]) -> None:
        with self.lock:
            for chat_id, delay in delays.items():
                self.chat_memory_delays[int(chat_id)] = float(delay)
            self.chat_memory_started.clear()
            self.chat_memory_completed.clear()

    def force_unauthorized(self, delays: dict[str, float]) -> None:
        with self.lock:
            for path, delay in delays.items():
                self.forced_401_delays[path] = float(delay)
            self.forced_401_completed.clear()

    def started_chats(self) -> list[int]:
        with self.lock:
            return list(self.chat_memory_started)

    def completed_chats(self) -> list[int]:
        with self.lock:
            return list(self.chat_memory_completed)

    def completed_forced_401(self) -> list[str]:
        with self.lock:
            return list(self.forced_401_completed)

    def request_paths(self) -> list[tuple[str, str]]:
        with self.lock:
            return list(self.requests)

    def _serialize_memory(self, row: dict) -> dict:
        return {
            "topic": row["topic"],
            "fact": row["fact"],
            "source_url": row["source_url"],
            "updated_at": row["updated_at"],
            "topic_max_chars": 100,
            "fact_max_chars": 2000,
        }

    def _find_config_entry(self, key: str) -> dict | None:
        for section in self.config_sections:
            for entry in section["keys"]:
                if entry["key"] == key:
                    return entry
        return None

    def _find_chat(self, chat_id: int) -> dict | None:
        for chat in self.chats:
            if chat["chat_id"] == chat_id:
                return chat
        return None

    def _find_task(self, task_id: int) -> dict | None:
        for task in self.tasks:
            if task["id"] == task_id:
                return task
        return None


class MockHTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, address, handler, mock: MockServer):
        self.mock = mock
        super().__init__(address, handler)


def _cookie_token(headers) -> str | None:
    raw = headers.get("Cookie", "")
    for pair in raw.split(";"):
        name, sep, value = pair.partition("=")
        if sep and name.strip() == SESSION_COOKIE and value.strip():
            return value.strip()
    return None


class MockHandler(BaseHTTPRequestHandler):
    server: MockHTTPServer

    def log_message(self, format, *args):
        return

    def do_GET(self):
        self._handle()

    def do_POST(self):
        self._handle()

    def do_PUT(self):
        self._handle()

    def do_DELETE(self):
        self._handle()

    def send_bytes(self, body: bytes, content_type: str, status: int = 200, headers=None):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if body:
            self.wfile.write(body)

    def send_json(self, payload, status: int = 200, headers=None):
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self.send_bytes(body, "application/json", status=status, headers=headers)

    def send_empty(self, status: int, headers=None):
        self.send_response(status)
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def _read_body(self) -> dict | None:
        length_text = self.headers.get("Content-Length") or "0"
        try:
            length = int(length_text)
        except ValueError:
            length = -1
        if length < 0 or length > (1 << 20):
            self.send_json({"error": "некорректная длина тела"}, status=400)
            return None
        raw = self.rfile.read(length) if length else b""
        if not raw:
            return {}
        try:
            parsed = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            self.send_json({"error": "некорректный JSON"}, status=400)
            return None
        if not isinstance(parsed, dict):
            self.send_json({"error": "ожидался JSON-объект"}, status=400)
            return None
        return parsed

    def _handle(self):
        try:
            self._dispatch()
        except (BrokenPipeError, ConnectionResetError):
            return
        except Exception as error:
            try:
                self.send_json({"error": f"mock error: {error}"}, status=500)
            except Exception:
                return

    def _dispatch(self):
        split = urllib.parse.urlsplit(self.path)
        path = split.path
        method = self.command
        if method == "GET" and path in ASSET_ROUTES:
            filename, content_type = ASSET_ROUTES[path]
            body = (WEB_ASSETS / filename).read_bytes()
            self.send_bytes(body, content_type, headers=ASSET_HEADERS)
            return
        if method == "GET" and path == FAVICON_ROUTE:
            self.send_empty(204)
            return
        if path.startswith("/api/"):
            body = self._read_body() if method != "GET" else {}
            if body is None:
                return
            query = urllib.parse.parse_qs(split.query)
            self.server.mock._handle_api(self, method, path, query, body)
            return
        self.send_json({"error": "not found"}, status=404)


def _parse_int(raw: str) -> int | None:
    try:
        return int(raw)
    except ValueError:
        return None


def _match_protected(method: str, path: str):
    if method == "GET" and path == "/api/usage/summary":
        return "usage_summary", {}
    if path == "/api/memory":
        if method == "GET":
            return "list_memory", {}
        if method == "POST":
            return "create_memory", {}
    match = re.fullmatch(r"/api/memory/([^/]+)", path)
    if match:
        topic = urllib.parse.unquote(match.group(1))
        if method == "PUT":
            return "update_memory", {"topic": topic}
        if method == "DELETE":
            return "delete_memory", {"topic": topic}
    if path == "/api/config":
        if method == "GET":
            return "get_config", {}
        if method == "PUT":
            return "put_config", {}
    if method == "GET" and path == "/api/chats":
        return "list_chats", {}
    match = re.fullmatch(r"/api/chats/([^/]+)/media/([^/]+)", path)
    if match and method == "GET":
        return "chat_media", {
            "chat_id": urllib.parse.unquote(match.group(1)),
            "message_id": urllib.parse.unquote(match.group(2)),
        }
    match = re.fullmatch(r"/api/chats/([^/]+)/memory", path)
    if match and method == "GET":
        return "get_chat_memory", {"chat_id": urllib.parse.unquote(match.group(1))}
    match = re.fullmatch(r"/api/chats/([^/]+)/forget", path)
    if match and method == "POST":
        return "forget_chat_message", {"chat_id": urllib.parse.unquote(match.group(1))}
    match = re.fullmatch(r"/api/chats/([^/]+)", path)
    if match:
        chat_id = urllib.parse.unquote(match.group(1))
        if method == "PUT":
            return "update_chat", {"chat_id": chat_id}
        if method == "DELETE":
            return "delete_chat", {"chat_id": chat_id}
    if path == "/api/scheduled-tasks":
        if method == "GET":
            return "list_tasks", {}
        if method == "POST":
            return "create_task", {}
    match = re.fullmatch(r"/api/scheduled-tasks/([^/]+)/run", path)
    if match and method == "POST":
        return "run_task", {"id": urllib.parse.unquote(match.group(1))}
    match = re.fullmatch(r"/api/scheduled-tasks/([^/]+)/runs", path)
    if match and method == "GET":
        return "list_runs", {"id": urllib.parse.unquote(match.group(1))}
    match = re.fullmatch(r"/api/scheduled-tasks/([^/]+)", path)
    if match:
        task_id = urllib.parse.unquote(match.group(1))
        if method == "PUT":
            return "update_task", {"id": task_id}
        if method == "DELETE":
            return "delete_task", {"id": task_id}
    if path == "/api/auth/password" and method == "POST":
        return "change_password", {}
    return None


def _handle_api(self: MockServer, handler: MockHandler, method: str, path: str, query, body: dict):
    with self.lock:
        self.requests.append((method, path))
    token = _cookie_token(handler.headers)

    if path == "/api/auth" and method == "GET":
        with self.lock:
            configured = self.configured
            signed_in = self.session_valid(token)
        if not configured:
            state = "setup"
        elif signed_in:
            state = "ok"
        else:
            state = "login"
        handler.send_json({"state": state})
        return

    if path == "/api/auth/setup" and method == "POST":
        password = body.get("password")
        if not isinstance(password, str):
            handler.send_json({"error": "пароль обязателен"}, status=422)
            return
        with self.lock:
            if self.configured:
                handler.send_json({"error": "Пароль уже задан"}, status=409)
                return
            if len(password) < 10:
                handler.send_json(
                    {"error": "Пароль должен быть не короче 10 символов"}, status=422
                )
                return
            if len(password) > 256:
                handler.send_json(
                    {"error": "Пароль должен быть не длиннее 256 символов"}, status=422
                )
                return
            self.configured = True
            self.password = password
        new_token = self.issue_session()
        handler.send_json(
            {"ok": True},
            headers={"Set-Cookie": _session_cookie(new_token)},
        )
        return

    if path == "/api/auth/login" and method == "POST":
        password = body.get("password")
        with self.lock:
            configured = self.configured
            stored = self.password
        if not configured or not isinstance(password, str) or password != stored:
            handler.send_json({"error": "Неверный пароль"}, status=401)
            return
        new_token = self.issue_session()
        handler.send_json(
            {"ok": True},
            headers={"Set-Cookie": _session_cookie(new_token)},
        )
        return

    if path == "/api/auth/logout" and method == "POST":
        if token:
            with self.lock:
                self.sessions.discard(token)
        handler.send_empty(204, headers={"Set-Cookie": _cleared_cookie()})
        return

    matched = _match_protected(method, path)
    if matched is None:
        handler.send_json({"error": "not found"}, status=404)
        return
    route, params = matched

    with self.lock:
        delay = self.forced_401_delays.pop(path, None)
    if delay is not None:
        time.sleep(delay)
        with self.lock:
            self.forced_401_completed.append(path)
        handler.send_json({"error": "нужна авторизация"}, status=401)
        return

    if not token or not self.session_valid(token):
        handler.send_json({"error": "нужна авторизация"}, status=401)
        return

    if route == "usage_summary":
        with self.lock:
            usage = copy.deepcopy(self.usage)
        handler.send_json(usage)
        return

    if route == "list_memory":
        with self.lock:
            rows = [self._serialize_memory(row) for row in self.memory_rows]
        handler.send_json(rows)
        return

    if route == "create_memory":
        topic = body.get("topic")
        fact = body.get("fact")
        source = body.get("source_url", "")
        if not isinstance(topic, str) or not topic.strip() or len(topic.strip()) > 100:
            handler.send_json({"error": "topic пустой или длиннее допустимого"}, status=400)
            return
        if not isinstance(fact, str) or not fact.strip():
            handler.send_json({"error": "пустой факт; для удаления есть DELETE"}, status=400)
            return
        row = {
            "topic": topic.strip(),
            "fact": fact.strip(),
            "source_url": source.strip() if isinstance(source, str) else "",
            "updated_at": int(time.time()),
        }
        with self.lock:
            if any(existing["topic"] == row["topic"] for existing in self.memory_rows):
                handler.send_json({"error": "запись уже существует"}, status=409)
                return
            self.memory_rows.append(row)
            payload = self._serialize_memory(row)
        handler.send_json(payload)
        return

    if route in ("update_memory", "delete_memory"):
        topic = params["topic"].strip()
        if route == "delete_memory":
            with self.lock:
                before = len(self.memory_rows)
                self.memory_rows = [row for row in self.memory_rows if row["topic"] != topic]
                deleted = len(self.memory_rows) != before
            if not deleted:
                handler.send_json({"error": "запись не найдена"}, status=404)
                return
            handler.send_json({"deleted": True, "topic": topic})
            return
        fact = body.get("fact")
        if not isinstance(fact, str):
            handler.send_json({"error": "факт обязателен"}, status=400)
            return
        new_topic = body.get("new_topic")
        if new_topic is not None:
            if not isinstance(new_topic, str) or not new_topic.strip() or len(new_topic.strip()) > 100:
                handler.send_json({"error": "topic пустой или длиннее допустимого"}, status=400)
                return
        with self.lock:
            row = next((item for item in self.memory_rows if item["topic"] == topic), None)
            if row is None:
                handler.send_json({"error": "запись не найдена"}, status=404)
                return
            row["fact"] = fact.strip()
            if "source_url" in body and isinstance(body["source_url"], str):
                row["source_url"] = body["source_url"].strip()
            if new_topic is not None:
                row["topic"] = new_topic.strip()
            row["updated_at"] = int(time.time())
            payload = self._serialize_memory(row)
        handler.send_json(payload)
        return

    if route == "get_config":
        with self.lock:
            sections = copy.deepcopy(self.config_sections)
        handler.send_json(sections)
        return

    if route == "put_config":
        key = body.get("key")
        if not isinstance(key, str):
            handler.send_json({"error": "key обязателен"}, status=400)
            return
        reset = bool(body.get("reset", False))
        with self.lock:
            entry = self._find_config_entry(key)
            if entry is None:
                handler.send_json({"error": "неизвестный ключ"}, status=400)
                return
            if reset:
                entry["value"] = copy.deepcopy(entry["default"])
            else:
                if "value" not in body:
                    handler.send_json({"error": "value обязателен"}, status=400)
                    return
                value = body["value"]
                kind = entry["kind"]
                valid = (
                    (kind == "bool" and isinstance(value, bool))
                    or (kind == "int" and isinstance(value, int) and not isinstance(value, bool))
                    or (
                        kind == "float"
                        and isinstance(value, (int, float))
                        and not isinstance(value, bool)
                    )
                    or (kind in ("string", "optional_string") and isinstance(value, str))
                    or (kind == "optional_int" and (value is None or isinstance(value, int)))
                )
                if not valid:
                    handler.send_json({"error": "неверный тип значения"}, status=400)
                    return
                entry["value"] = value
            response = {
                "key": key,
                "value": copy.deepcopy(entry["value"]),
                "reset": reset,
                "restart_required": True,
            }
        handler.send_json(response)
        return

    if route == "list_chats":
        with self.lock:
            chats = copy.deepcopy(self.chats)
        handler.send_json(
            {
                "defaults": {"router_mode": "off", "router_min_confidence": 0.6},
                "chats": chats,
            }
        )
        return

    if route == "update_chat":
        chat_id = _parse_int(params["chat_id"])
        if chat_id is None:
            handler.send_json({"error": "chat_id должен быть числом"}, status=400)
            return
        with self.lock:
            chat = self._find_chat(chat_id)
            if chat is None:
                handler.send_json({"error": "чат не найден"}, status=404)
                return
            if "router_mode" in body:
                mode = body["router_mode"]
                if mode not in ("off", "jev"):
                    handler.send_json({"error": "router_mode должен быть одним из: off, jev"}, status=400)
                    return
                chat["router_mode"] = mode
            if "router_min_confidence" in body:
                confidence = body["router_min_confidence"]
                if (
                    isinstance(confidence, bool)
                    or not isinstance(confidence, (int, float))
                    or not 0 <= float(confidence) <= 1
                ):
                    handler.send_json({"error": "router_min_confidence вне диапазона"}, status=400)
                    return
                chat["router_min_confidence"] = float(confidence)
            enabled = body.get("enabled")
            if "enabled" in body:
                if not isinstance(enabled, bool):
                    handler.send_json({"error": "enabled должен быть логическим"}, status=400)
                    return
                chat["enabled"] = enabled
            payload = {
                "chat_id": chat_id,
                "router_mode": chat["router_mode"],
                "router_min_confidence": chat["router_min_confidence"],
                "enabled": enabled,
            }
        handler.send_json(payload)
        return

    if route == "delete_chat":
        chat_id = _parse_int(params["chat_id"])
        if chat_id is None:
            handler.send_json({"error": "chat_id должен быть числом"}, status=400)
            return
        with self.lock:
            chat = self._find_chat(chat_id)
            if chat is None:
                deleted = False
            else:
                deleted = True
                chat["router_mode"] = "off"
                chat["router_min_confidence"] = 0.6
        handler.send_json({"chat_id": chat_id, "deleted": deleted})
        return

    if route == "get_chat_memory":
        chat_id = _parse_int(params["chat_id"])
        if chat_id is None:
            handler.send_json({"error": "chat_id должен быть числом"}, status=400)
            return
        before_raw = query.get("before_id", [None])[0]
        limit_raw = query.get("limit", [None])[0]
        before_id = None
        if before_raw is not None:
            before_id = _parse_int(before_raw)
            if before_id is None or before_id <= 0:
                handler.send_json(
                    {"error": "before_id должен быть положительным числом"}, status=400
                )
                return
        limit = 100
        if limit_raw is not None:
            parsed_limit = _parse_int(limit_raw)
            if parsed_limit is None or parsed_limit <= 0:
                handler.send_json(
                    {"error": "limit должен быть положительным числом"}, status=400
                )
                return
            limit = min(parsed_limit, 100)
        with self.lock:
            delay = self.chat_memory_delays.pop(chat_id, None)
            self.chat_memory_started.append(chat_id)
        if delay:
            time.sleep(delay)
        with self.lock:
            memory = copy.deepcopy(self.chat_memories.get(chat_id, {"messages": []}))
            self.chat_memory_completed.append(chat_id)
        messages = memory.get("messages", [])
        if before_id is not None:
            messages = [item for item in messages if item["id"] < before_id]
        has_more = len(messages) > limit
        page_messages = messages[:limit]
        handler.send_json(
            {
                "chat_id": chat_id,
                "messages": page_messages,
                "has_more": has_more,
            }
        )
        return

    if route == "forget_chat_message":
        chat_id = _parse_int(params["chat_id"])
        if chat_id is None:
            handler.send_json({"error": "chat_id должен быть числом"}, status=400)
            return
        message_id = body.get("id")
        if not isinstance(message_id, int) or isinstance(message_id, bool):
            handler.send_json({"error": "id обязателен"}, status=400)
            return
        with self.lock:
            memory = self.chat_memories.setdefault(chat_id, {"messages": []})
            message = next(
                (item for item in memory["messages"] if item["id"] == message_id), None
            )
            if message is None:
                handler.send_json({"error": "сообщение не найдено"}, status=404)
                return
            message["forgotten"] = True
            message["flags"] |= 16
            message["compacted"] = True
        handler.send_json({"chat_id": chat_id, "id": message_id, "forgotten": True})
        return

    if route == "chat_media":
        chat_id = _parse_int(params["chat_id"])
        message_id = _parse_int(params["message_id"])
        if chat_id is None or message_id is None:
            handler.send_json({"error": "некорректный идентификатор"}, status=400)
            return
        with self.lock:
            memory = self.chat_memories.get(chat_id, {"messages": []})
            message = next(
                (item for item in memory["messages"] if item["id"] == message_id), None
            )
            available = bool(
                message
                and message.get("media")
                and message["media"].get("available")
            )
        if not available:
            handler.send_json({"error": "медиа не найдено"}, status=404)
            return
        handler.send_bytes(
            TINY_PNG,
            "image/png",
            headers={
                "X-Content-Type-Options": "nosniff",
                "Cache-Control": "private, max-age=3600",
                "Accept-Ranges": "bytes",
            },
        )
        return

    if route == "list_tasks":
        with self.lock:
            defaults = copy.deepcopy(self.task_defaults)
            tasks = copy.deepcopy(self.tasks)
        if query.get("chat_id"):
            try:
                chat_filter = int(query["chat_id"][0])
                tasks = [task for task in tasks if task["chat_id"] == chat_filter]
            except ValueError:
                pass
        handler.send_json({"defaults": defaults, "tasks": tasks})
        return

    if route == "create_task":
        chat_id = body.get("chat_id")
        prompt = body.get("prompt")
        cron_expr = body.get("cron_expr")
        enabled = body.get("enabled", True)
        if not isinstance(chat_id, int) or isinstance(chat_id, bool):
            handler.send_json({"error": "chat_id обязателен"}, status=400)
            return
        if not isinstance(prompt, str) or not prompt.strip():
            handler.send_json({"error": "prompt обязателен"}, status=400)
            return
        if not isinstance(cron_expr, str) or not cron_expr.strip():
            handler.send_json({"error": "cron_expr обязателен"}, status=400)
            return
        if not isinstance(enabled, bool):
            handler.send_json({"error": "enabled должен быть логическим"}, status=400)
            return
        spend_cap = body.get("spend_cap_usd", self.task_defaults["task_spend_cap_usd"])
        if isinstance(spend_cap, bool) or not isinstance(spend_cap, (int, float)):
            handler.send_json({"error": "spend_cap_usd должен быть числом"}, status=400)
            return
        now = int(time.time())
        with self.lock:
            task_id = self.next_task_id
            self.next_task_id += 1
            task = {
                "id": task_id,
                "chat_id": chat_id,
                "author_id": 1,
                "prompt": prompt.strip(),
                "cron_expr": cron_expr.strip(),
                "enabled": enabled,
                "approval_status": "approved",
                "spend_cap_usd": float(spend_cap),
                "spend_cap_microdollars": int(round(float(spend_cap) * 1_000_000)),
                "spent_today_usd": 0.0,
                "spent_today_microdollars": 0,
                "created_at": now,
                "approved_at": now,
                "last_run_at": None,
                "next_run_at": None,
                "next_runs": [],
                "last_run": None,
            }
            self.tasks.append(task)
            self.task_runs[task_id] = []
            payload = copy.deepcopy(task)
        handler.send_json(payload, status=201)
        return

    if route == "update_task":
        task_id = _parse_int(params["id"])
        if task_id is None:
            handler.send_json({"error": "id должен быть числом"}, status=400)
            return
        with self.lock:
            task = self._find_task(task_id)
            if task is None:
                handler.send_json({"error": "задача не найдена"}, status=404)
                return
            if "prompt" in body:
                if not isinstance(body["prompt"], str) or not body["prompt"].strip():
                    handler.send_json({"error": "prompt обязателен"}, status=400)
                    return
                task["prompt"] = body["prompt"].strip()
            if "cron_expr" in body:
                if not isinstance(body["cron_expr"], str) or not body["cron_expr"].strip():
                    handler.send_json({"error": "cron_expr обязателен"}, status=400)
                    return
                task["cron_expr"] = body["cron_expr"].strip()
            if "enabled" in body:
                if not isinstance(body["enabled"], bool):
                    handler.send_json({"error": "enabled должен быть логическим"}, status=400)
                    return
                task["enabled"] = body["enabled"]
            if "spend_cap_usd" in body:
                spend_cap = body["spend_cap_usd"]
                if isinstance(spend_cap, bool) or not isinstance(spend_cap, (int, float)):
                    handler.send_json({"error": "spend_cap_usd должен быть числом"}, status=400)
                    return
                task["spend_cap_usd"] = float(spend_cap)
                task["spend_cap_microdollars"] = int(round(float(spend_cap) * 1_000_000))
            payload = copy.deepcopy(task)
        handler.send_json(payload)
        return

    if route == "delete_task":
        task_id = _parse_int(params["id"])
        if task_id is None:
            handler.send_json({"error": "id должен быть числом"}, status=400)
            return
        with self.lock:
            before = len(self.tasks)
            self.tasks = [task for task in self.tasks if task["id"] != task_id]
            deleted = len(self.tasks) != before
        if not deleted:
            handler.send_json({"error": "задача не найдена"}, status=404)
            return
        handler.send_json({"task_id": task_id, "deleted": True})
        return

    if route == "run_task":
        task_id = _parse_int(params["id"])
        if task_id is None:
            handler.send_json({"error": "id должен быть числом"}, status=400)
            return
        now = int(time.time())
        with self.lock:
            task = self._find_task(task_id)
            if task is None:
                handler.send_json({"error": "задача не найдена"}, status=404)
                return
            run_id = self.next_run_id
            self.next_run_id += 1
            run = {
                "id": run_id,
                "task_id": task_id,
                "trigger": "manual",
                "status": "success",
                "error_code": "",
                "preview": "",
                "cost_usd": 0.0,
                "cost_microdollars": 0,
                "started_at": now,
                "finished_at": now,
            }
            self.task_runs.setdefault(task_id, []).insert(0, run)
        handler.send_json({"run_id": run_id}, status=202)
        return

    if route == "list_runs":
        task_id = _parse_int(params["id"])
        if task_id is None:
            handler.send_json({"error": "id должен быть числом"}, status=400)
            return
        with self.lock:
            if self._find_task(task_id) is None:
                handler.send_json({"error": "задача не найдена"}, status=404)
                return
            runs = copy.deepcopy(self.task_runs.get(task_id, []))
        handler.send_json({"task_id": task_id, "runs": runs})
        return

    if route == "change_password":
        current = body.get("current")
        new = body.get("new")
        with self.lock:
            if not isinstance(current, str) or current != self.password:
                handler.send_json({"error": "Неверный пароль"}, status=401)
                return
            if not isinstance(new, str) or len(new) < 10:
                handler.send_json(
                    {"error": "Пароль должен быть не короче 10 символов"}, status=422
                )
                return
            if len(new) > 256:
                handler.send_json(
                    {"error": "Пароль должен быть не длиннее 256 символов"}, status=422
                )
                return
            self.password = new
            for active in list(self.sessions):
                if active != token:
                    self.sessions.discard(active)
        handler.send_json({"ok": True})
        return

    handler.send_json({"error": "not found"}, status=404)


MockServer._handle_api = _handle_api


class Page:
    def __init__(self, cdp: Cdp, session_id: str):
        self.cdp = cdp
        self.session_id = session_id
        self.console_errors: list[str] = []
        self.exceptions: list[str] = []
        self.csp_violations: list[str] = []
        self.log_errors: list[dict] = []
        self.cdp.add_listener(self._on_event)
        for domain in ("Page.enable", "Runtime.enable", "Log.enable"):
            self.send(domain)

    def send(self, method: str, params: dict | None = None) -> dict:
        return self.cdp.send(method, params or {}, session_id=self.session_id)

    def _on_event(self, method: str, params: dict, session_id: str | None) -> None:
        if session_id is not None and session_id != self.session_id:
            return
        if method == "Runtime.consoleAPICalled":
            if params.get("type") not in ("error", "assert"):
                return
            parts = []
            for arg in params.get("args") or []:
                if "value" in arg:
                    parts.append(str(arg["value"]))
                elif "description" in arg:
                    parts.append(str(arg["description"]))
                else:
                    parts.append(str(arg.get("type", "")))
            self.console_errors.append(" ".join(parts)[:400])
        elif method == "Runtime.exceptionThrown":
            details = params.get("exceptionDetails") or {}
            exception = details.get("exception") or {}
            text = exception.get("description") or details.get("text") or "uncaught exception"
            self.exceptions.append(str(text)[:400])
        elif method == "Log.entryAdded":
            entry = params.get("entry") or {}
            if entry.get("level") != "error":
                return
            text = str(entry.get("text", ""))
            source = str(entry.get("source", ""))
            if source == "security" or "Content Security Policy" in text:
                self.csp_violations.append(text[:400])
            else:
                self.log_errors.append(
                    {"source": source, "text": text, "url": str(entry.get("url", ""))}
                )

    def evaluate(self, expression: str):
        result = self.send(
            "Runtime.evaluate",
            {
                "expression": expression,
                "returnByValue": True,
                "awaitPromise": True,
            },
        )
        if "exceptionDetails" in result:
            details = result["exceptionDetails"]
            exception = details.get("exception") or {}
            message = exception.get("description") or details.get("text") or "script error"
            raise CheckFailed(f"page script failed: {message}")
        payload = result.get("result") or {}
        if "value" in payload:
            return payload["value"]
        if payload.get("type") == "undefined":
            return None
        return payload.get("description")

    def wait_for(self, expression: str, timeout: float = 10.0, description: str = "condition"):
        deadline = time.monotonic() + timeout
        last_error = None
        while time.monotonic() < deadline:
            try:
                value = self.evaluate(expression)
                if value:
                    return value
                last_error = None
            except (CheckFailed, CdpError) as error:
                last_error = error
            time.sleep(0.05)
        detail = f"timed out waiting for {description}"
        if last_error:
            detail += f": {last_error}"
        raise CheckFailed(detail)

    def open_url(self, url: str, clear_storage: bool = True) -> None:
        self.send("Page.navigate", {"url": "about:blank"})
        self.wait_for(
            'location.href === "about:blank" && document.readyState === "complete"',
            timeout=10.0,
            description="blank page",
        )
        script_id = None
        if clear_storage:
            result = self.send(
                "Page.addScriptToEvaluateOnNewDocument",
                {"source": "try { localStorage.clear(); } catch (error) {}"},
            )
            script_id = result.get("identifier")
        try:
            nav = self.send("Page.navigate", {"url": url})
            if nav.get("errorText"):
                raise CheckFailed(f"navigation to {url} failed: {nav['errorText']}")
            expected = url.split("#", 1)[0]
            self.wait_for(
                f"location.href.split('#')[0] === {json.dumps(expected)} && "
                'document.readyState === "complete"',
                timeout=10.0,
                description=f"page {url}",
            )
        finally:
            if script_id:
                try:
                    self.send(
                        "Page.removeScriptToEvaluateOnNewDocument",
                        {"identifier": script_id},
                    )
                except CdpError:
                    pass

    def set_viewport(self, width: int, height: int) -> None:
        self.send(
            "Emulation.setDeviceMetricsOverride",
            {
                "width": width,
                "height": height,
                "deviceScaleFactor": 1,
                "mobile": False,
            },
        )

    def set_color_scheme(self, scheme: str) -> None:
        self.send(
            "Emulation.setEmulatedMedia",
            {"features": [{"name": "prefers-color-scheme", "value": scheme}]},
        )

    def clear_cookies(self) -> None:
        self.send("Network.clearBrowserCookies")

    def set_cookie(self, url: str, token: str) -> None:
        self.send(
            "Network.setCookie",
            {
                "name": SESSION_COOKIE,
                "value": token,
                "url": url,
                "path": "/",
                "httpOnly": True,
                "sameSite": "Strict",
            },
        )

    def click(self, selector: str) -> None:
        selector_js = json.dumps(selector)
        self.evaluate(
            f"""(() => {{
  const element = document.querySelector({selector_js});
  if (!element) throw new Error("missing selector " + {selector_js});
  element.click();
  return true;
}})()"""
        )

    def set_value(self, selector: str, value) -> None:
        selector_js = json.dumps(selector)
        value_js = json.dumps(value, ensure_ascii=False)
        self.evaluate(
            f"""(() => {{
  const element = document.querySelector({selector_js});
  if (!element) throw new Error("missing selector " + {selector_js});
  if (element.type === "checkbox") {{
    element.checked = Boolean({value_js});
  }} else {{
    element.focus();
    element.value = {value_js};
  }}
  element.dispatchEvent(new Event("input", {{ bubbles: true }}));
  element.dispatchEvent(new Event("change", {{ bubbles: true }}));
  return true;
}})()"""
        )

    def dispatch_key(self, key: str, code: str, virtual_key: int) -> None:
        for event_type in ("rawKeyDown", "keyUp"):
            self.send(
                "Input.dispatchKeyEvent",
                {
                    "type": event_type,
                    "key": key,
                    "code": code,
                    "windowsVirtualKeyCode": virtual_key,
                    "nativeVirtualKeyCode": virtual_key,
                },
            )

    def pump(self, duration: float = 0.15) -> None:
        deadline = time.monotonic() + duration
        while time.monotonic() < deadline:
            remaining = max(0.01, deadline - time.monotonic())
            if not self.cdp.pump(min(0.05, remaining)):
                time.sleep(0.01)

    def unexpected_errors(self) -> list[str]:
        errors = []
        errors.extend(f"console: {item}" for item in self.console_errors)
        errors.extend(f"exception: {item}" for item in self.exceptions)
        errors.extend(f"csp: {item}" for item in self.csp_violations)
        for entry in self.log_errors:
            if entry["source"] == "network" and "status of 401" in entry["text"]:
                continue
            errors.append(f"log[{entry['source']}]: {entry['text']}")
        return errors


class Chromium:
    def __init__(self, executable: str, startup_timeout: float = 15.0):
        self.executable = executable
        self.startup_timeout = startup_timeout
        self.profile: Path | None = None
        self.log_file = None
        self.proc: subprocess.Popen | None = None
        self.cdp: Cdp | None = None
        self.page: Page | None = None

    def _wait_devtools(self) -> tuple[int, str]:
        assert self.profile is not None
        port_file = self.profile / "DevToolsActivePort"
        deadline = time.monotonic() + self.startup_timeout
        while time.monotonic() < deadline:
            if self.proc is not None and self.proc.poll() is not None:
                tail = ""
                log_path = self.profile / "chromium.log"
                try:
                    tail = log_path.read_text(encoding="utf-8", errors="replace")[-500:]
                except OSError:
                    pass
                raise Unavailable(
                    f"chromium exited with status {self.proc.returncode}: {tail}".strip()
                )
            try:
                lines = port_file.read_text(encoding="utf-8").splitlines()
                if len(lines) >= 2:
                    return int(lines[0]), lines[1]
            except (OSError, ValueError):
                pass
            time.sleep(0.05)
        raise Unavailable("chromium did not expose a DevTools port")

    def __enter__(self):
        self.profile = Path(tempfile.mkdtemp(prefix="maksut-e2e-web-"))
        log_path = self.profile / "chromium.log"
        self.log_file = open(log_path, "wb")
        args = [
            self.executable,
            "--headless=new",
            "--disable-gpu",
            "--no-sandbox",
            "--disable-dev-shm-usage",
            "--remote-debugging-port=0",
            f"--user-data-dir={self.profile}",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-sync",
            "--metrics-recording-only",
            "--mute-audio",
            "--hide-scrollbars",
            "about:blank",
        ]
        self.proc = subprocess.Popen(
            args,
            stdout=subprocess.DEVNULL,
            stderr=self.log_file,
        )
        try:
            port, path = self._wait_devtools()
            self.cdp = Cdp(f"ws://127.0.0.1:{port}{path}")
            target = self.cdp.send("Target.createTarget", {"url": "about:blank"})
            attached = self.cdp.send(
                "Target.attachToTarget",
                {"targetId": target["targetId"], "flatten": True},
            )
            self.page = Page(self.cdp, attached["sessionId"])
        except Exception:
            self.close()
            raise
        return self

    def __exit__(self, exc_type, exc, tb):
        self.close()

    def close(self) -> None:
        if self.cdp is not None:
            try:
                self.cdp.close()
            except OSError:
                pass
            self.cdp = None
        if self.proc is not None:
            if self.proc.poll() is None:
                self.proc.terminate()
                try:
                    self.proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    self.proc.kill()
                    try:
                        self.proc.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        pass
            self.proc = None
        if self.log_file is not None:
            try:
                self.log_file.close()
            except OSError:
                pass
            self.log_file = None
        if self.profile is not None:
            shutil.rmtree(self.profile, ignore_errors=True)
            self.profile = None


def _truthy(value: str | None) -> bool:
    return bool(value) and value.strip().lower() in {"1", "true", "yes", "on"}


def locate_chromium(explicit: str | None = None, environ=None) -> str:
    env = os.environ if environ is None else environ
    candidate = explicit or env.get(CHROME_ENV)
    if candidate:
        path = Path(candidate).expanduser()
        if path.is_file() and os.access(path, os.X_OK):
            return str(path)
        found = shutil.which(candidate)
        if found:
            return found
        raise Unavailable(f"chromium is not executable: {candidate}")
    for name in CHROMIUM_CANDIDATES:
        found = shutil.which(name)
        if found:
            return found
    searched = ", ".join(CHROMIUM_CANDIDATES)
    raise Unavailable(f"chromium is not installed (searched {searched})")


def _open_logged_in(
    page: Page,
    server: MockServer,
    base_url: str,
    *,
    width: int = 1365,
    height: int = 900,
    scheme: str = "dark",
    fragment: str = "",
) -> None:
    token = server.issue_session()
    page.clear_cookies()
    page.set_cookie(base_url, token)
    page.set_viewport(width, height)
    page.set_color_scheme(scheme)
    page.open_url(base_url + fragment)
    page.wait_for(
        """(() => {
  const tabs = document.getElementById("tabs");
  return Boolean(tabs && !tabs.hidden && document.readyState === "complete");
})()""",
        description="authenticated panel",
    )


def _http_status(url: str) -> int:
    request = urllib.request.Request(url, method="GET")
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return response.status
    except urllib.error.HTTPError as error:
        return error.code


def _parse_css_color(value: str) -> tuple[int, int, int] | None:
    text = value.strip().lower()
    if text.startswith("#"):
        digits = text[1:]
        if len(digits) == 3:
            digits = "".join(char * 2 for char in digits)
        if len(digits) == 6:
            try:
                return tuple(int(digits[index:index + 2], 16) for index in (0, 2, 4))
            except ValueError:
                return None
    match = re.fullmatch(
        r"rgba?\(\s*(\d+)[,\s]+(\d+)[,\s]+(\d+)(?:[,\s/]+[\d.]+)?\s*\)", text
    )
    if match:
        return tuple(int(match.group(index)) for index in (1, 2, 3))
    return None


def _relative_luminance(rgb: tuple[int, int, int]) -> float:
    channels = []
    for value in rgb:
        channel = value / 255
        channels.append(
            channel / 12.92 if channel <= 0.03928 else ((channel + 0.055) / 1.055) ** 2.4
        )
    return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2]


def _contrast_ratio(first: tuple[int, int, int], second: tuple[int, int, int]) -> float:
    high = max(_relative_luminance(first), _relative_luminance(second))
    low = min(_relative_luminance(first), _relative_luminance(second))
    return (high + 0.05) / (low + 0.05)


def check_auth_401(page: Page, server: MockServer, base_url: str) -> str:
    server.reset()
    for path in ("/api/memory", "/api/config", "/api/chats", "/api/usage/summary"):
        status = _http_status(base_url.rstrip("/") + path)
        if status != 401:
            raise CheckFailed(f"unauthenticated {path} returned {status}")
    page.clear_cookies()
    page.set_viewport(1365, 900)
    page.set_color_scheme("dark")
    page.open_url(base_url)
    page.wait_for(
        """(() => {
  const auth = document.getElementById("auth");
  const form = document.getElementById("auth-login");
  return Boolean(auth && !auth.hidden && form && !form.hidden);
})()""",
        description="login screen",
    )
    error_text = page.evaluate('document.getElementById("error").textContent.trim()')
    if error_text:
        raise CheckFailed(f"error region leaked text: {error_text}")

    page.set_value("#login-password", "wrong-password")
    page.click("#auth-login button[type=submit]")
    page.wait_for(
        'document.getElementById("auth-status").textContent.includes("Неверный пароль")',
        timeout=5.0,
        description="wrong-password message",
    )
    if page.evaluate('document.getElementById("login-password").value') != "wrong-password":
        raise CheckFailed("password input was cleared after a 401 login failure")
    if page.evaluate('document.getElementById("error").textContent.trim()') != "":
        raise CheckFailed("error region filled during a 401 login failure")

    page.set_value("#login-password", server.password)
    page.click("#auth-login button[type=submit]")
    page.wait_for(
        """(() => {
  const tabs = document.getElementById("tabs");
  const auth = document.getElementById("auth");
  return Boolean(tabs && !tabs.hidden && auth && auth.hidden);
})()""",
        timeout=5.0,
        description="signed-in panel",
    )
    if page.evaluate('document.getElementById("error").textContent.trim()') != "":
        raise CheckFailed("error region filled after signing in")

    with server.lock:
        server.sessions.clear()
    server.force_unauthorized({"/api/memory": 0.3, "/api/config": 1.2})
    page.evaluate(
        """(() => {
  document.getElementById("tab-config").click();
  document.getElementById("tab-memory").click();
  return true;
})()"""
    )
    page.wait_for(
        """(() => {
  const auth = document.getElementById("auth");
  const form = document.getElementById("auth-login");
  return Boolean(auth && !auth.hidden && form && !form.hidden);
})()""",
        timeout=5.0,
        description="login screen after expired session",
    )
    time.sleep(0.15)
    if page.evaluate('document.getElementById("error").textContent.trim()') != "":
        raise CheckFailed("error region leaked text on unauthorized response")
    page.set_value("#login-password", "race-typed-value")
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        done = set(server.completed_forced_401())
        if {"/api/memory", "/api/config"} <= done:
            break
        time.sleep(0.05)
    else:
        raise CheckFailed("timed out waiting for both unauthorized responses")
    time.sleep(0.3)
    if page.evaluate('document.getElementById("login-password").value') != "race-typed-value":
        raise CheckFailed("password input was cleared by a repeated 401")
    if page.evaluate('document.getElementById("error").textContent.trim()') != "":
        raise CheckFailed("error region filled during repeated 401")
    page.set_value("#login-password", server.password)
    page.click("#auth-login button[type=submit]")
    page.wait_for(
        """(() => {
  const tabs = document.getElementById("tabs");
  const auth = document.getElementById("auth");
  return Boolean(tabs && !tabs.hidden && auth && auth.hidden);
})()""",
        timeout=5.0,
        description="signed-in panel after repeated 401",
    )
    return "401 gate, login errors stay in auth-status, draft survives 401, login succeeds"


def check_tabs_and_a11y(page: Page, server: MockServer, base_url: str) -> str:
    server.reset()
    _open_logged_in(page, server, base_url, width=1365, height=900, scheme="dark")
    page.wait_for(
        'document.getElementById("tabs").getAttribute("aria-orientation") === "vertical"',
        timeout=5.0,
        description="vertical tabs on desktop",
    )
    orientation = page.evaluate('document.getElementById("tabs").getAttribute("aria-orientation")')
    if orientation != "vertical":
        raise CheckFailed(f"desktop tabs orientation is {orientation!r}")
    page.evaluate('document.getElementById("tab-memory").focus()')
    if page.evaluate("document.activeElement.id") != "tab-memory":
        raise CheckFailed("could not focus #tab-memory")
    page.dispatch_key("ArrowDown", "ArrowDown", 40)
    page.wait_for(
        """(() => {
  const tab = document.getElementById("tab-config");
  const panel = document.getElementById("panel-config");
  const previous = document.getElementById("tab-memory");
  return Boolean(
    document.activeElement === tab &&
    tab.getAttribute("aria-selected") === "true" &&
    previous.getAttribute("aria-selected") === "false" &&
    panel && !panel.hidden
  );
})()""",
        timeout=5.0,
        description="ArrowDown switches to config tab",
    )
    page.evaluate('document.getElementById("panel-config").focus()')
    if page.evaluate("document.activeElement.id") != "panel-config":
        raise CheckFailed("could not focus #panel-config")
    outline = page.evaluate(
        'getComputedStyle(document.getElementById("panel-config")).outlineStyle'
    )
    if outline != "none":
        raise CheckFailed(f"programmatically focused panel outline is {outline!r}")

    page.set_viewport(390, 844)
    page.wait_for(
        """(() => {
  const tabs = document.getElementById("tabs");
  return Boolean(
    window.innerWidth === 390 &&
    tabs.getAttribute("aria-orientation") === "horizontal"
  );
})()""",
        timeout=5.0,
        description="horizontal tabs on mobile",
    )
    geometry = page.evaluate(
        """(() => {
  const tabs = document.getElementById("tabs");
  const last = document.getElementById("tab-access");
  const rect = last.getBoundingClientRect();
  return {
    width: window.innerWidth,
    scrollWidth: tabs.scrollWidth,
    lastRight: rect.right,
    orientation: tabs.getAttribute("aria-orientation")
  };
})()"""
    )
    if geometry["orientation"] != "horizontal":
        raise CheckFailed(f"mobile tabs orientation is {geometry['orientation']!r}")
    if geometry["scrollWidth"] > geometry["width"]:
        raise CheckFailed(
            f"tabs scrollWidth {geometry['scrollWidth']} exceeds viewport {geometry['width']}"
        )
    if geometry["lastRight"] > geometry["width"]:
        raise CheckFailed(
            f"#tab-access right {geometry['lastRight']} exceeds viewport {geometry['width']}"
        )
    return "vertical tabs with ArrowDown and no panel outline; mobile tabs fit 390px"


def check_spend_widget(page: Page, server: MockServer, base_url: str) -> str:
    server.reset()
    _open_logged_in(page, server, base_url, width=1365, height=900, scheme="dark")
    page.wait_for(
        """(() => {
  const spend = document.getElementById("sidebar-spend");
  if (!spend || spend.hidden) return false;
  const style = getComputedStyle(spend);
  const rect = spend.getBoundingClientRect();
  return style.display !== "none" && rect.width > 0 && rect.height > 0;
})()""",
        timeout=5.0,
        description="visible desktop spend widget",
    )
    page.wait_for(
        """(() => {
  const day = document.getElementById("spend-day").textContent.trim();
  const week = document.getElementById("spend-week").textContent.trim();
  return day !== "—" && day.startsWith("$") && week !== "—" && week.startsWith("$");
})()""",
        timeout=5.0,
        description="populated spend widget",
    )
    day = page.evaluate('document.getElementById("spend-day").textContent.trim()')
    week = page.evaluate('document.getElementById("spend-week").textContent.trim()')
    if day != "$1.25" or week != "$4.5":
        raise CheckFailed(f"spend widget shows day={day!r} week={week!r}")
    if ("GET", "/api/usage/summary") not in server.request_paths():
        raise CheckFailed("usage summary was not requested")
    return f"desktop spend visible with day {day} and week {week}"


def check_config_dirty_filter(page: Page, server: MockServer, base_url: str) -> str:
    server.reset()
    _open_logged_in(
        page, server, base_url, width=1365, height=900, scheme="dark", fragment="#config"
    )
    control = '[data-config-key="log.level"][data-config-role="control"]'
    save = '[data-config-key="log.level"][data-config-role="save"]'
    page.wait_for(
        """(() => {
  const input = document.querySelector('[data-config-key="log.level"][data-config-role="control"]');
  const button = document.querySelector('[data-config-key="log.level"][data-config-role="save"]');
  if (!input || !button) return false;
  const details = input.closest("details");
  return Boolean(details && details.open && !document.getElementById("panel-config").hidden);
})()""",
        timeout=5.0,
        description="config editor loaded",
    )
    if not page.evaluate(f"document.querySelector({json.dumps(save)}).hidden"):
        raise CheckFailed("row save button is visible before editing")
    page.set_value(control, "trace")
    page.wait_for(
        f"""(() => {{
  const button = document.querySelector({json.dumps(save)});
  if (!button || button.hidden) return false;
  const rect = button.getBoundingClientRect();
  return rect.width > 0 && rect.height > 0;
}})()""",
        timeout=5.0,
        description="save button revealed by draft",
    )
    page.set_value("#config-search", "лог")
    page.wait_for(
        f"""(() => {{
  const input = document.querySelector({json.dumps(control)});
  return Boolean(input && input.value === "trace");
}})()""",
        timeout=5.0,
        description="draft kept while filtering",
    )
    page.set_value("#config-search", "zzz-no-match")
    page.wait_for(
        """document.querySelectorAll("#config-sections details").length === 0 &&
document.getElementById("config-empty").hidden === false""",
        timeout=5.0,
        description="empty filter state",
    )
    page.set_value("#config-search", "")
    page.wait_for(
        f"""(() => {{
  const input = document.querySelector({json.dumps(control)});
  const button = document.querySelector({json.dumps(save)});
  if (!input || !button || input.value !== "trace" || button.hidden) return false;
  const rect = button.getBoundingClientRect();
  return rect.width > 0 && rect.height > 0;
}})()""",
        timeout=5.0,
        description="draft restored after clearing filter",
    )
    return "editing reveals save; draft survives filter and clear"


def check_tasks_collapse(page: Page, server: MockServer, base_url: str) -> str:
    server.reset()
    _open_logged_in(
        page, server, base_url, width=1365, height=900, scheme="dark", fragment="#tasks"
    )
    page.wait_for(
        """(() => {
  const edit = document.getElementById("task-edit-7");
  const editor = document.getElementById("task-editor-7");
  return Boolean(
    edit && editor &&
    !document.getElementById("panel-tasks").hidden &&
    editor.hidden &&
    edit.getAttribute("aria-expanded") === "false"
  );
})()""",
        timeout=5.0,
        description="collapsed task row",
    )
    page.click("#task-edit-7")
    page.wait_for(
        """(() => {
  const edit = document.getElementById("task-edit-7");
  const editor = document.getElementById("task-editor-7");
  if (!editor || editor.hidden || edit.getAttribute("aria-expanded") !== "true") return false;
  const rect = editor.getBoundingClientRect();
  return rect.width > 0 && rect.height > 0;
})()""",
        timeout=5.0,
        description="expanded task editor",
    )
    page.set_value("#task-editor-7 textarea", "Новый черновик промпта")
    page.wait_for(
        'document.getElementById("task-save-7").disabled === false',
        timeout=5.0,
        description="task draft enables save",
    )
    page.click("#task-edit-7")
    page.wait_for(
        """(() => {
  const edit = document.getElementById("task-edit-7");
  const editor = document.getElementById("task-editor-7");
  return Boolean(
    editor.hidden &&
    getComputedStyle(editor).display === "none" &&
    edit.getAttribute("aria-expanded") === "false"
  );
})()""",
        timeout=5.0,
        description="collapsed task editor after draft",
    )
    return "task editor collapses with a draft"


def check_chats_race(page: Page, server: MockServer, base_url: str) -> str:
    server.reset()
    server.schedule_chat_memory_delays({1001: 1.0, 1002: 0.0})
    _open_logged_in(
        page, server, base_url, width=1365, height=900, scheme="dark", fragment="#chats"
    )
    page.wait_for(
        """(() => {
  const panel = document.getElementById("panel-chats");
  const button = document.querySelector('button.chat-list-item[data-chat-id="1002"]');
  return Boolean(panel && !panel.hidden && button);
})()""",
        timeout=5.0,
        description="chat list with chat B",
    )
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        if 1001 in server.started_chats():
            break
        time.sleep(0.02)
    else:
        raise CheckFailed("slow chat A memory request did not start")
    page.click('button.chat-list-item[data-chat-id="1002"]')
    page.wait_for(
        """(() => {
  const title = document.getElementById("chat-title");
  const row = document.querySelector('#chat-memory-view li.message[data-message-id="201"]');
  return Boolean(title && title.textContent === "Чат B" && row);
})()""",
        timeout=5.0,
        description="chat B messages",
    )
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        if 1001 in server.completed_chats():
            break
        time.sleep(0.02)
    else:
        raise CheckFailed("slow chat A memory response never completed")
    time.sleep(0.2)
    page.wait_for(
        """(() => {
  const title = document.getElementById("chat-title");
  const row = document.querySelector('#chat-memory-view li.message[data-message-id="201"]');
  const summary = document.querySelector('#chat-memory-view textarea[aria-label="Сводка"]');
  return Boolean(title && title.textContent === "Чат B" && row && !summary);
})()""",
        timeout=2.0,
        description="chat B messages after slow A response",
    )
    text = page.evaluate(
        """document.querySelector('#chat-memory-view li.message[data-message-id="201"] .body').textContent"""
    )
    if text != "Привет из чата B":
        raise CheckFailed(f"late chat A response overwrote chat B with {text!r}")
    return "rapid chat A to B switch keeps B messages after slow A response"


def check_chats_honest_memory(page: Page, server: MockServer, base_url: str) -> str:
    server.reset()
    _open_logged_in(
        page, server, base_url, width=1365, height=900, scheme="dark", fragment="#chats"
    )
    page.wait_for(
        """(() => {
  const button = document.querySelector('button.chat-list-item[data-chat-id="1002"]');
  return Boolean(button && !document.getElementById("panel-chats").hidden);
})()""",
        timeout=5.0,
        description="chat list with chat B",
    )
    page.click('button.chat-list-item[data-chat-id="1002"]')
    page.wait_for(
        """(() => document.querySelectorAll('#chat-memory-view li.message').length === 3)()""",
        timeout=5.0,
        description="chat B stored messages",
    )
    state = page.evaluate(
        """(() => {
  const view = document.getElementById("chat-memory-view");
  const meta = document.getElementById("chat-meta");
  const historical = view.querySelector('li.message[data-message-id="202"]');
  const forgotten = view.querySelector('li.message[data-message-id="203"]');
  const active = view.querySelector('li.message[data-message-id="201"]');
  const badges = (row) => Array.from(row.querySelectorAll(".badge")).map((node) => node.textContent.trim());
  const forgetButton = (row) => Array.from(row.querySelectorAll("button"))
    .find((node) => node.textContent.trim() === "Забыть");
  const buttons = Array.from(view.querySelectorAll("button"))
    .map((node) => node.textContent.trim());
  return {
    summaryTextarea: Boolean(view.querySelector('textarea[aria-label="Сводка"]')),
    summaryCopy: /сводк/i.test(view.textContent) || /сводк/i.test(meta.textContent),
    staleBadge: /сжато|сжати/i.test(view.textContent),
    summaryButtons: buttons.filter((text) => /сводк/i.test(text)),
    historicalBadges: historical ? badges(historical) : [],
    historicalForget: historical ? Boolean(forgetButton(historical)) : false,
    forgottenBadges: forgotten ? badges(forgotten) : [],
    forgottenForget: forgotten ? Boolean(forgetButton(forgotten)) : false,
    activeForget: active ? Boolean(forgetButton(active)) : false,
  };
})()"""
    )
    if state["summaryTextarea"] or state["summaryCopy"] or state["summaryButtons"]:
        raise CheckFailed(f"summary controls or copy remain: {state}")
    if state["staleBadge"]:
        raise CheckFailed(f"stale compaction badge remains: {state}")
    if "вне недавнего контекста" not in state["historicalBadges"]:
        raise CheckFailed(f"historical compacted row lacks honest badge: {state}")
    if not state["historicalForget"] or not state["activeForget"]:
        raise CheckFailed(f"non-forgotten rows must offer Забыть: {state}")
    if "забыто" not in state["forgottenBadges"] or state["forgottenForget"]:
        raise CheckFailed(f"forgotten row state is wrong: {state}")
    return "no summary controls; honest historical badge; Забыть offered on non-forgotten rows"


def check_chats_pagination(page: Page, server: MockServer, base_url: str) -> str:
    server.reset()
    total = 125
    with server.lock:
        server.chat_memories[1001]["messages"] = [
            _message(
                msg_id,
                1,
                "Владелец",
                "user",
                f"История #{msg_id}",
                1700000000 + msg_id,
            )
            for msg_id in range(total, 0, -1)
        ]
        for chat in server.chats:
            if chat["chat_id"] == 1001:
                chat["messages_total"] = total
                chat["messages_active"] = total
    _open_logged_in(
        page, server, base_url, width=1365, height=900, scheme="dark", fragment="#chats"
    )
    page.wait_for(
        """(() => {
  const rows = document.querySelectorAll('#chat-memory-view li.message');
  const more = document.querySelector('#chat-memory-view .messages-more');
  return rows.length === 100 && Boolean(more && !more.hidden);
})()""",
        timeout=5.0,
        description="initial 100 messages with load-more footer",
    )
    page.evaluate(
        """(() => {
  const more = document.querySelector('#chat-memory-view .messages-more');
  more.scrollIntoView({ behavior: 'instant', block: 'end' });
})()"""
    )
    page.wait_for(
        f"""(() => {{
  const rows = document.querySelectorAll('#chat-memory-view li.message');
  const more = document.querySelector('#chat-memory-view .messages-more');
  return rows.length === {total} && Boolean(more && more.hidden);
}})()""",
        timeout=5.0,
        description="all 125 messages loaded on scroll",
    )
    oldest_text = page.evaluate(
        """(() => {
  const rows = document.querySelectorAll('#chat-memory-view li.message .body');
  return rows.length ? rows[rows.length - 1].textContent : '';
})()"""
    )
    if oldest_text != "История #1":
        raise CheckFailed(f"expected oldest message 'История #1', got {oldest_text!r}")
    return "scrolling to bottom auto-loads remaining 25 messages (100 -> 125) and hides footer"


def check_lightbox_and_light(page: Page, server: MockServer, base_url: str) -> str:
    server.reset()
    _open_logged_in(
        page, server, base_url, width=1365, height=900, scheme="light", fragment="#chats"
    )
    page.wait_for(
        """(() => {
  const frames = document.querySelectorAll(".chat-media-frame");
  return frames.length >= 2 && !document.getElementById("panel-chats").hidden;
})()""",
        timeout=5.0,
        description="media thumbnails",
    )
    page.evaluate(
        """(() => {
  const frames = document.querySelectorAll(".chat-media-frame");
  frames[0].scrollIntoView({ block: "center" });
  return true;
})()"""
    )
    page.wait_for(
        """(() => {
  const images = Array.from(document.querySelectorAll(".chat-media-frame img"));
  return images.length >= 2 && images.every((image) => image.complete && image.naturalWidth > 0);
})()""",
        timeout=5.0,
        description="loaded media thumbnails",
    )
    if not page.evaluate('window.matchMedia("(prefers-color-scheme: light)").matches'):
        raise CheckFailed("light color scheme was not emulated")

    danger_text = page.evaluate(
        'getComputedStyle(document.documentElement).getPropertyValue("--danger").trim()'
    )
    danger = _parse_css_color(danger_text)
    if danger is None:
        raise CheckFailed(f"cannot parse --danger value {danger_text!r}")
    background = _parse_css_color("#f5f5f7")
    assert background is not None
    danger_contrast = _contrast_ratio(danger, background)
    if danger != (185, 28, 28) and danger_contrast < 4.5:
        raise CheckFailed(
            f"--danger {danger_text!r} has contrast {danger_contrast:.2f} against #f5f5f7"
        )

    page.evaluate('document.querySelectorAll(".chat-media-frame")[0].focus()')
    page.click(".chat-media-frame")
    page.wait_for(
        """(() => {
  const dialog = document.querySelector("dialog.lightbox");
  return Boolean(dialog && dialog.open);
})()""",
        timeout=5.0,
        description="open media lightbox",
    )
    details = page.evaluate(
        """(() => {
  const dialog = document.querySelector("dialog.lightbox");
  const live = dialog.querySelector(':scope > [aria-live="polite"]');
  const bar = dialog.querySelector(".lightbox-bar");
  const caption = dialog.querySelector(".lightbox-caption");
  return {
    describedBy: dialog.getAttribute("aria-describedby"),
    liveDirect: Boolean(live && live.parentElement === dialog && live.getAttribute("aria-live") === "polite"),
    liveNotInBar: Boolean(live && bar && !bar.contains(live)),
    liveVisible: Boolean(live && !live.hidden && !live.closest("[hidden]") && getComputedStyle(live).display !== "none"),
    barHidden: bar.hidden,
    caption: caption.textContent.trim()
  };
})()"""
    )
    if not details["liveDirect"] or not details["liveNotInBar"] or not details["liveVisible"]:
        raise CheckFailed(f"lightbox live region placement is wrong: {details}")
    if details["describedBy"] != "lightbox-caption":
        raise CheckFailed(f"lightbox aria-describedby is {details['describedBy']!r}")
    if details["barHidden"] or "Фото с подписью" not in details["caption"]:
        raise CheckFailed(f"lightbox caption was not shown: {details}")

    page.click(".lightbox-next")
    page.wait_for(
        """(() => {
  const dialog = document.querySelector("dialog.lightbox");
  const counter = dialog && dialog.querySelector(".lightbox-counter");
  return Boolean(dialog && dialog.open && counter && counter.textContent.trim() === "2 / 2");
})()""",
        timeout=5.0,
        description="second lightbox item",
    )
    second = page.evaluate(
        """(() => {
  const dialog = document.querySelector("dialog.lightbox");
  const live = dialog.querySelector(':scope > [aria-live="polite"]');
  const bar = dialog.querySelector(".lightbox-bar");
  return {
    describedBy: dialog.hasAttribute("aria-describedby"),
    barHidden: bar.hidden,
    liveDirect: Boolean(live && live.parentElement === dialog),
    liveVisible: Boolean(live && !live.closest("[hidden]") && getComputedStyle(live).display !== "none")
  };
})()"""
    )
    if second["describedBy"]:
        raise CheckFailed("lightbox aria-describedby did not clear for an uncaptioned item")
    if not second["barHidden"]:
        raise CheckFailed("lightbox caption bar stayed visible without a description")
    if not second["liveDirect"] or not second["liveVisible"]:
        raise CheckFailed(f"lightbox live region hidden without caption: {second}")

    disabled_controls = page.evaluate(
        """(() => {
  const dialog = document.querySelector("dialog.lightbox");
  return Array.from(dialog.querySelectorAll("button"))
    .filter((button) => button.disabled || button.getAttribute("aria-disabled") === "true")
    .map((button) => {
      const style = getComputedStyle(button);
      return {
        label: button.getAttribute("aria-label") || button.textContent.trim(),
        color: style.color,
        background: style.backgroundColor,
        border: style.borderTopColor
      };
    });
})()"""
    )
    if not disabled_controls:
        raise CheckFailed("no disabled lightbox controls were found")
    for control in disabled_controls:
        foreground = _parse_css_color(control["color"])
        background_color = _parse_css_color(control["background"])
        border_color = _parse_css_color(control["border"])
        if foreground is None or background_color is None or border_color is None:
            raise CheckFailed(f"cannot parse disabled control colors: {control}")
        contrast = _contrast_ratio(foreground, background_color)
        if (
            _relative_luminance(foreground) < 0.3
            or _relative_luminance(background_color) > 0.05
            or _relative_luminance(border_color) > 0.1
            or contrast < 4.5
        ):
            raise CheckFailed(
                f"disabled lightbox control {control['label']!r} colors are {control}"
            )

    page.dispatch_key("Escape", "Escape", 27)
    page.wait_for(
        """(() => {
  const dialog = document.querySelector("dialog.lightbox");
  return Boolean(dialog && !dialog.open);
})()""",
        timeout=5.0,
        description="lightbox closed by Escape",
    )
    page.wait_for(
        """(() => {
  const frame = document.querySelectorAll(".chat-media-frame")[0];
  return Boolean(frame && document.activeElement === frame);
})()""",
        timeout=5.0,
        description="focus returned to media thumbnail",
    )
    return (
        f"lightbox live region direct, aria-describedby clears, "
        f"disabled controls light on dark, Esc restores focus, --danger contrast "
        f"{danger_contrast:.2f}:1"
    )


def check_console_clean(page: Page, server: MockServer, base_url: str) -> str:
    server.reset()
    _open_logged_in(page, server, base_url, width=1365, height=900, scheme="dark")
    tabs = (
        ("tab-memory", "panel-memory"),
        ("tab-config", "panel-config"),
        ("tab-chats", "panel-chats"),
        ("tab-tasks", "panel-tasks"),
        ("tab-access", "panel-access"),
    )
    for tab, panel in tabs:
        page.click(f"#{tab}")
        page.wait_for(
            f'!document.getElementById("{panel}").hidden',
            timeout=5.0,
            description=f"{panel} visible",
        )
        page.wait_for(
            'document.getElementById("status").textContent !== "Загрузка…"',
            timeout=5.0,
            description=f"{tab} load complete",
        )
    page.pump(0.25)
    errors = page.unexpected_errors()
    if errors:
        summary = "; ".join(errors[:3])
        raise CheckFailed(f"{len(errors)} browser errors: {summary}")
    return "0 console errors, 0 exceptions, 0 CSP violations"


CHECKS = {
    "auth-401": check_auth_401,
    "tabs-and-a11y": check_tabs_and_a11y,
    "spend-widget": check_spend_widget,
    "config-dirty-filter": check_config_dirty_filter,
    "tasks-collapse": check_tasks_collapse,
    "chats-race": check_chats_race,
    "chats-honest-memory": check_chats_honest_memory,
    "chats-pagination": check_chats_pagination,
    "lightbox-and-light": check_lightbox_and_light,
    "console-clean": check_console_clean,
}


def render(results: list[Result]) -> str:
    return "\n".join(
        f"{result.status.upper():4} {result.name}: {result.detail}" for result in results
    )


def run_checks(page: Page, server: MockServer, base_url: str, names) -> list[Result]:
    results = []
    for name in names:
        try:
            detail = CHECKS[name](page, server, base_url)
        except CheckFailed as error:
            results.append(Result(name, "fail", str(error).splitlines()[0]))
        except Exception as error:
            results.append(Result(name, "fail", f"{type(error).__name__}: {error}"))
        else:
            results.append(Result(name, "pass", detail))
    return results


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run the owner web panel in headless Chromium.")
    parser.add_argument(
        "--chrome",
        help=f"Chromium binary; defaults to ${CHROME_ENV} or {', '.join(CHROMIUM_CANDIDATES)}",
    )
    parser.add_argument("--require", action="store_true", help="turn a missing Chromium into a failure")
    parser.add_argument(
        "--check-name",
        "--check",
        dest="check",
        choices=CHECK_NAMES,
        help="run one check instead of all",
    )
    args = parser.parse_args(argv)
    require = args.require or _truthy(os.environ.get(REQUIRE_ENV))
    try:
        chrome = locate_chromium(args.chrome)
    except Unavailable as error:
        print(f"SKIP web-ui: {error}")
        return 1 if require else 0
    names = [args.check] if args.check else list(CHECK_NAMES)
    print(f"e2e web-ui: {len(names)} check(s) via {chrome}")
    try:
        with MockServer() as server, Chromium(chrome) as browser:
            results = run_checks(browser.page, server, server.base_url, names)
            print(render(results))
    except Unavailable as error:
        print(f"SKIP web-ui: {error}")
        return 1 if require else 0
    except Exception as error:
        print(f"FAIL launch: {type(error).__name__}: {error}")
        return 1
    if any(result.status == "fail" for result in results):
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
