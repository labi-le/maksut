#!/usr/bin/env python3
"""Drive the deployed bot through a real Telegram account to prove a feature works.

The Bot API never shows a bot the messages another bot sends, so the driver has to
be an MTProto user session. The `telegram-mcp` server holds one and exposes
send/list tools over streamable HTTP; this module is a thin MCP client plus the
checks, and it needs no bot token, api_id or session string of its own.

GitHub Actions cannot reach that server (it lives on the owner's host), so this
runs locally, during implementation, before a pull request. Configuration is
`self-improve/e2e.json` (see `example.e2e.json`), overridable through the
`MAKSUT_E2E_*` environment variables.

The MCP client below is deliberately stdlib-only, unlike `tools/build_sticker_index.py`
(which runs under `uv run --with mcp --with httpx`): this module is also a test in the
repository suite, and that suite runs under a bare `python3 -m unittest` on hosts that
have no third-party packages installed.

    python3 tools/e2e_telegram.py
    MAKSUT_E2E_REQUIRE=1 python3 tools/e2e_telegram.py

Exit codes: 0 passed or skipped, 1 a check failed, 2 the configuration is invalid.
A missing config or an unreachable MCP server is a skip because the module also
runs inside the repository suite on hosts without a session; `require` (config
key or `MAKSUT_E2E_REQUIRE=1`) turns that skip into a failure for the final run.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import secrets
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, replace
from pathlib import Path

try:
    from tools.e2e_memory import (
        DockerEvidence,
        EvidenceFailed,
        EvidenceUnavailable,
        Fixture,
        FixtureInvalidated,
        analyze_turn_logs,
        contains_marker,
        validate_fixture,
        validate_probe,
    )
except ModuleNotFoundError:
    from e2e_memory import (
        DockerEvidence,
        EvidenceFailed,
        EvidenceUnavailable,
        Fixture,
        FixtureInvalidated,
        analyze_turn_logs,
        contains_marker,
        validate_fixture,
        validate_probe,
    )

CONFIG_ENV = "MAKSUT_E2E_CONFIG"
CHAT_ENV = "MAKSUT_E2E_CHAT_ID"
MCP_URL_ENV = "MAKSUT_E2E_MCP_URL"
BOT_ENV = "MAKSUT_E2E_BOT_USERNAME"
MEDIA_ENV = "MAKSUT_E2E_MEDIA_URL"
STICKER_ENV = "MAKSUT_E2E_STICKER_PROMPT"
TOOL_ENV = "MAKSUT_E2E_TOOL_PROMPT"
PYTHON_PROMPT_ENV = "MAKSUT_E2E_PYTHON_PROMPT"
PYTHON_EXPECT_ENV = "MAKSUT_E2E_PYTHON_EXPECT"
MEME_PROMPT_ENV = "MAKSUT_E2E_MEME_PROMPT"
SCHEDULED_PROMPT_ENV = "MAKSUT_E2E_SCHEDULED_PROMPT"
SCHEDULED_EDIT_PROMPT_ENV = "MAKSUT_E2E_SCHEDULED_EDIT_PROMPT"
MEMORY_CHECK_ENV = "MAKSUT_E2E_MEMORY_CHECK"
OLD_FACT_FIXTURES_ENV = "MAKSUT_E2E_MEMORY_OLD_FACT_FIXTURES"
EVIDENCE_CONTAINER_ENV = "MAKSUT_E2E_EVIDENCE_CONTAINER"
REQUIRE_ENV = "MAKSUT_E2E_REQUIRE"

DEFAULT_CONFIG = Path("self-improve/e2e.json")
DEFAULT_MCP_URL = "http://127.0.0.1:8932/mcp"
# The pinned telegram-mcp supports 2024-11-05 .. 2026-07-28 and defaults to this one.
PROTOCOL_VERSION = "2025-11-25"

MAX_BODY = 4 << 20
MAX_TIMEOUT_SECS = 900.0
MAX_POLL_SECS = 60.0
MAX_POLL_LIMIT = 50
FFPROBE_TIMEOUT_SECS = 60
REQUEST_TIMEOUT_SECS = 20.0
MEMORY_FILLER_COUNT = 5
MEMORY_FILLER_REPEATS = 95

SUPPORTED_KEYS = frozenset(
    {
        "chat_id",
        "bot_username",
        "mcp_url",
        "prompt",
        "timeout_secs",
        "poll_secs",
        "media_url",
        "media_timeout_secs",
        "sticker_prompt",
        "tool_prompt",
        "python_prompt",
        "python_expect",
        "meme_prompt",
        "scheduled_prompt",
        "scheduled_edit_prompt",
        "memory_check",
        "memory_old_fact_fixtures",
        "evidence_container",
        "require",
    }
)

# Literal markup in an outgoing message means the bot escaped or shipped its own
# tags instead of formatting them. Printed tool-call syntax is the same defect in
# a provider dialect: `<tool_call>` JSON, and the fullwidth-bar tags (U+FF5C)
# DeepSeek emits when it answers without a tool schema.
MARKUP_TAG = re.compile(
    r"</?(?:b|strong|i|em|u|s|code|pre|a|tg-emoji)(?:\s+[a-z-]+=\"[^\"]*\")*\s*/?>"
    r"|</?tool_call>"
    r"|<\uff5c",
    re.IGNORECASE,
)
# Values that must never reach a chat: bot tokens and explicit secret assignments.
SECRET_PATTERNS = (
    re.compile(r"\b\d{8,10}:[A-Za-z0-9_-]{35}\b"),
    re.compile(r"\bBOT_TOKEN\s*="),
    re.compile(r"\bTELEGRAM_(?:API_HASH|SESSION)\s*="),
)
DOWNLOADED = re.compile(r"^Media downloaded to (.*?)\.?$", re.DOTALL)
# The generic turn-failure texts mean the model produced no answer at all.
FAILED_REPLY = re.compile(
    r"Не получилось ответить|кончился лимит шагов|модель вернула (?:пустой ответ|только разметку)|"
    r"внутренняя ошибка|не удалось загрузить контекст|"
    r"ллмка (?:временно отвалилась|отвалилась по таймауту|вернула ошибку|вернула некорректный ответ|отклонила запрос)"
)
FIRST_LINK = re.compile(
    r"https?://[^\s<>\"'）)]+"
    r"|(?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+[a-z]{2,}(?:/[^\s<>\"'）)]*)?",
    re.IGNORECASE,
)
PREVIEW_MARKER = re.compile(r"(?i:предпросмотр|не создан)")
CREATE_MARKER = "Задача создана ("
USERNAME_TAG = re.compile(r"\(@([A-Za-z0-9_]+)\)")
REPLY_TO_TAG = re.compile(r"^reply to (\d+)$")
SENT_MESSAGE_ID = re.compile(r"\bmessage_id=(\d+)\b")
PROGRESS_PATTERNS = tuple(
    re.compile(pattern)
    for pattern in (
        r"^💭$",
        r"^Обрабатываю результаты$",
        r"^Формирую ответ$",
        r"^🔎 Ищу(?:$|: | «)",
        r"^🔎 Пробую \S+$",
        r"^🔎 Проверяю формат$",
        r"^📚 Обрабатываю результаты поиска$",
        r"^📚 Обрабатываю результаты GitHub$",
        r"^📚 \d+/\d+ запроса · источников: \d+$",
        r"^🌐 Открываю \S",
        r"^🔁 Перенаправление \d+/\d+ на \S",
        r"^📄 Загружаю \S+$",
        r"^📄 Разбираю \S+$",
        r"^📄 Найдено совпадений: \d+$",
        r"^📄 Проверено файлов: \d+(?: · совпадений: \d+)?$",
        r"^🐙 Ищу (?:коммиты|issue и PR)(?:$|: | «)",
        r"^🐙 Открываю issue/PR #\d+$",
        r"^💬 Читаю комментарии #\d+$",
        r"^✍️ Публикую комментарий в #\d+$",
        r"^🛠 Ищу на трекерах$",
        r"^👁 Описываю изображение$",
        r"^🖼 Скачиваю изображение с \S",
        r"^📂 (?:Читаю|Сканирую) \S",
    )
)
TOOL_EVIDENCE_TOOLS = frozenset({"web_search", "read_url", "research"})
HANDLER_SPAN = re.compile(r"handle_message\{([^}]*)\}")
CHAT_FIELD = re.compile(r"(?:^|\s)chat_id=(-?\d+)(?:\s|$)")
MESSAGE_FIELD = re.compile(r"(?:^|\s)message_id=(\d+)(?:\s|$)")
TOOL_FINISHED = re.compile(
    r'\btool finished\b[^\n]*?\btool="?([A-Za-z0-9_]+)"?(?=\s|$)[^\n]*?\boutcome\s*=\s*"?ok"?'
)
TURN_FINISHED_OK = re.compile(r'\bchat turn finished\b[^\n]*?\boutcome\s*=\s*"?ok"?')


class ConfigError(Exception):
    """The configuration file or the environment is unusable."""


class Unavailable(Exception):
    """The MCP server cannot be reached: a skip, not a failed check."""


class Failed(Exception):
    """A check found real breakage."""


@dataclass(frozen=True)
class Config:
    chat_id: str
    bot_username: str
    mcp_url: str = DEFAULT_MCP_URL
    prompt: str = "ping"
    timeout_secs: float = 120.0
    poll_secs: float = 2.0
    media_url: str = ""
    media_timeout_secs: float = 300.0
    sticker_prompt: str = ""
    tool_prompt: str = ""
    python_prompt: str = ""
    python_expect: str = "56088"
    meme_prompt: str = ""
    scheduled_prompt: str = ""
    scheduled_edit_prompt: str = ""
    memory_check: bool = False
    memory_old_fact_fixtures: tuple[Fixture, ...] = ()
    evidence_container: str = ""
    require: bool = False


@dataclass(frozen=True)
class Result:
    name: str
    status: str
    detail: str


@dataclass(frozen=True)
class ToolTrace:
    message_id: int
    tools: tuple[str, ...]


def _number(value: object, key: str, maximum: float) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise ConfigError(f"{key} must be a number")
    if not 0 < float(value) <= maximum:
        raise ConfigError(f"{key} must be in (0, {maximum:g}]")
    return float(value)


def _text(value: object, key: str, *, required: bool) -> str:
    if not isinstance(value, str):
        raise ConfigError(f"{key} must be a string")
    stripped = value.strip()
    if required and not stripped:
        raise ConfigError(f"{key} must not be empty")
    return stripped


def _chat_id(value: object) -> str:
    if isinstance(value, bool):
        raise ConfigError("chat_id must be a number or a string")
    if isinstance(value, int):
        return str(value)
    return _text(value, "chat_id", required=True)


def _mcp_url(value: object) -> str:
    url = _text(value, "mcp_url", required=True)
    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme not in {"http", "https"} or not parsed.netloc:
        raise ConfigError("mcp_url must be an http(s) URL")
    return url


def _container(value: object) -> str:
    container = _text(value, "evidence_container", required=False)
    if container and not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}", container):
        raise ConfigError("evidence_container must be a Docker container name")
    return container


def _fixtures(value: object) -> tuple[Fixture, ...]:
    if not isinstance(value, list):
        raise ConfigError("memory_old_fact_fixtures must be a list")
    fixtures = []
    for index, item in enumerate(value):
        if not isinstance(item, dict):
            raise ConfigError(f"memory_old_fact_fixtures[{index}] must be an object")
        unknown = sorted(set(item) - {"query", "marker"})
        if unknown:
            raise ConfigError(
                f"memory_old_fact_fixtures[{index}] has unknown key(s): {', '.join(unknown)}"
            )
        fixtures.append(
            Fixture(
                query=_text(
                    item.get("query"),
                    f"memory_old_fact_fixtures[{index}].query",
                    required=True,
                ),
                marker=_text(
                    item.get("marker"),
                    f"memory_old_fact_fixtures[{index}].marker",
                    required=True,
                ),
            )
        )
    return tuple(fixtures)


def _fixtures_env(value: str) -> list:
    try:
        parsed = json.loads(value)
    except ValueError as error:
        raise ConfigError(f"memory_old_fact_fixtures is not valid JSON: {error}") from error
    _fixtures(parsed)
    return parsed


def _truthy(value: object, key: str = "require") -> bool:
    if isinstance(value, bool):
        return value
    if isinstance(value, str):
        return value.strip().lower() in {"1", "true", "yes", "on"}
    raise ConfigError(f"{key} must be a boolean")


def build_config(raw: dict, default_mcp_url: str = DEFAULT_MCP_URL) -> Config:
    unknown = sorted(set(raw) - SUPPORTED_KEYS)
    if unknown:
        raise ConfigError(f"unknown key(s): {', '.join(unknown)}")
    if "chat_id" not in raw:
        raise ConfigError("chat_id is required")
    if "bot_username" not in raw:
        raise ConfigError("bot_username is required")
    return Config(
        chat_id=_chat_id(raw["chat_id"]),
        bot_username=_text(raw["bot_username"], "bot_username", required=True).lstrip("@"),
        mcp_url=_mcp_url(raw.get("mcp_url", default_mcp_url)),
        prompt=_text(raw.get("prompt", "ping"), "prompt", required=True),
        timeout_secs=_number(raw.get("timeout_secs", 120.0), "timeout_secs", MAX_TIMEOUT_SECS),
        poll_secs=_number(raw.get("poll_secs", 2.0), "poll_secs", MAX_POLL_SECS),
        media_url=_text(raw.get("media_url", ""), "media_url", required=False),
        media_timeout_secs=_number(
            raw.get("media_timeout_secs", 300.0), "media_timeout_secs", MAX_TIMEOUT_SECS
        ),
        sticker_prompt=_text(raw.get("sticker_prompt", ""), "sticker_prompt", required=False),
        tool_prompt=_text(raw.get("tool_prompt", ""), "tool_prompt", required=False),
        python_prompt=_text(raw.get("python_prompt", ""), "python_prompt", required=False),
        python_expect=_text(raw.get("python_expect", "56088"), "python_expect", required=False),
        meme_prompt=_text(raw.get("meme_prompt", ""), "meme_prompt", required=False),
        scheduled_prompt=_text(raw.get("scheduled_prompt", ""), "scheduled_prompt", required=False),
        scheduled_edit_prompt=_text(
            raw.get("scheduled_edit_prompt", ""), "scheduled_edit_prompt", required=False
        ),
        memory_check=_truthy(raw.get("memory_check", False), "memory_check"),
        memory_old_fact_fixtures=_fixtures(raw.get("memory_old_fact_fixtures", [])),
        evidence_container=_container(raw.get("evidence_container", "")),
        require=_truthy(raw.get("require", False), "require"),
    )


def load_config(path: Path | None = None, environ: dict | None = None) -> Config | None:
    """Return the configuration, or None when no source was provided at all."""
    env = os.environ if environ is None else environ
    configured = env.get(CONFIG_ENV)
    source = Path(configured) if configured else (path or DEFAULT_CONFIG)
    try:
        text = source.read_text(encoding="utf-8")
    except FileNotFoundError:
        text = None
    except OSError as error:
        raise ConfigError(f"cannot read {source}: {error.strerror}") from error
    raw: dict = {}
    if text is not None:
        try:
            loaded = json.loads(text)
        except ValueError as error:
            raise ConfigError(f"{source}: invalid JSON: {error}") from error
        if not isinstance(loaded, dict):
            raise ConfigError(f"{source}: expected a JSON object")
        raw = dict(loaded)
    overrides = (
        (CHAT_ENV, "chat_id", _chat_id),
        (MCP_URL_ENV, "mcp_url", _mcp_url),
        (BOT_ENV, "bot_username", lambda value: _text(value, "bot_username", required=True)),
        (MEDIA_ENV, "media_url", lambda value: _text(value, "media_url", required=False)),
        (STICKER_ENV, "sticker_prompt", lambda value: _text(value, "sticker_prompt", required=False)),
        (TOOL_ENV, "tool_prompt", lambda value: _text(value, "tool_prompt", required=False)),
        (PYTHON_PROMPT_ENV, "python_prompt", lambda value: _text(value, "python_prompt", required=False)),
        (PYTHON_EXPECT_ENV, "python_expect", lambda value: _text(value, "python_expect", required=False)),
        (MEME_PROMPT_ENV, "meme_prompt", lambda value: _text(value, "meme_prompt", required=False)),
        (SCHEDULED_PROMPT_ENV, "scheduled_prompt", lambda value: _text(value, "scheduled_prompt", required=False)),
        (
            SCHEDULED_EDIT_PROMPT_ENV,
            "scheduled_edit_prompt",
            lambda value: _text(value, "scheduled_edit_prompt", required=False),
        ),
        (MEMORY_CHECK_ENV, "memory_check", lambda value: _truthy(value, "memory_check")),
        (OLD_FACT_FIXTURES_ENV, "memory_old_fact_fixtures", _fixtures_env),
        (EVIDENCE_CONTAINER_ENV, "evidence_container", _container),
        (REQUIRE_ENV, "require", lambda value: _truthy(value, "require")),
    )
    provided = text is not None
    for name, key, parse in overrides:
        value = env.get(name)
        if value is None or not value.strip():
            continue
        raw[key] = parse(value)
        provided = True
    if not provided:
        return None
    shared_url = (env.get("TELEGRAM_MCP_URL") or "").strip()
    return build_config(raw, _mcp_url(shared_url) if shared_url else DEFAULT_MCP_URL)


def _truncate(value: bytes | str, limit: int = 300) -> str:
    text = value.decode("utf-8", "replace") if isinstance(value, bytes) else value
    collapsed = " ".join(text.split())
    return collapsed[:limit] + ("…" if len(collapsed) > limit else "")


def _sse_messages(text: str) -> list[dict]:
    """JSON-RPC messages carried by server-sent events, one `data:` payload each."""
    events: list[str] = []
    pending: list[str] = []
    for line in text.splitlines():
        if not line.strip():
            if pending:
                events.append("\n".join(pending))
                pending = []
            continue
        if line.startswith("data:"):
            pending.append(line[5:].lstrip())
    if pending:
        events.append("\n".join(pending))
    messages = []
    for event in events:
        try:
            value = json.loads(event)
        except ValueError:
            continue
        if isinstance(value, dict):
            messages.append(value)
    return messages


class Mcp:
    """Minimal streamable-HTTP MCP client: initialize, tools/list, tools/call."""

    def __init__(self, url: str, *, timeout: float = REQUEST_TIMEOUT_SECS) -> None:
        self.url = url
        self.timeout = timeout
        self.session: str | None = None
        self._next_id = 0

    def initialize(self) -> None:
        self._rpc(
            "initialize",
            {
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "maksut-e2e", "version": "1"},
            },
        )
        self._post({"jsonrpc": "2.0", "method": "notifications/initialized"}, expect_reply=False)

    def tools(self) -> list[str]:
        result = self._rpc("tools/list", {})
        tools = result.get("tools") if isinstance(result, dict) else None
        if not isinstance(tools, list):
            raise Failed("MCP tools/list returned no tool array")
        return [tool["name"] for tool in tools if isinstance(tool, dict) and "name" in tool]

    def call(self, name: str, arguments: dict) -> str:
        result = self._rpc("tools/call", {"name": name, "arguments": arguments})
        if not isinstance(result, dict):
            raise Failed(f"{name} returned no result object")
        text = "\n".join(
            part.get("text", "")
            for part in result.get("content") or []
            if isinstance(part, dict) and part.get("type") == "text"
        )
        if result.get("isError"):
            raise Failed(f"{name} failed: {_truncate(text)}")
        return text

    def _rpc(self, method: str, params: dict) -> dict:
        self._next_id += 1
        message = self._post({"jsonrpc": "2.0", "id": self._next_id, "method": method, "params": params})
        if "error" in message:
            error = message["error"]
            detail = error.get("message") if isinstance(error, dict) else error
            raise Failed(f"MCP {method}: {_truncate(str(detail))}")
        result = message.get("result")
        if not isinstance(result, dict):
            raise Failed(f"MCP {method} returned no result object")
        return result

    def _post(self, payload: dict, *, expect_reply: bool = True) -> dict:
        body = json.dumps(payload).encode()
        headers = {
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
            "MCP-Protocol-Version": PROTOCOL_VERSION,
        }
        if self.session:
            headers["Mcp-Session-Id"] = self.session
        request = urllib.request.Request(self.url, data=body, headers=headers, method="POST")
        try:
            with urllib.request.urlopen(request, timeout=self.timeout) as response:
                self.session = response.headers.get("Mcp-Session-Id") or self.session
                content_type = (response.headers.get("Content-Type") or "").lower()
                raw = response.read(MAX_BODY + 1)
        except urllib.error.HTTPError as error:
            raise Unavailable(f"MCP answered HTTP {error.code}: {_truncate(error.read(MAX_BODY))}") from error
        except (urllib.error.URLError, OSError, TimeoutError) as error:
            raise Unavailable(f"MCP unreachable at {self.url}: {type(error).__name__}") from error
        if len(raw) > MAX_BODY:
            raise Unavailable(f"MCP response exceeded {MAX_BODY} bytes")
        if not expect_reply:
            return {}
        text = raw.decode("utf-8", "replace")
        if "text/event-stream" in content_type:
            messages = _sse_messages(text)
        else:
            try:
                parsed = json.loads(text)
            except ValueError as error:
                raise Unavailable(f"MCP returned non-JSON body: {_truncate(text)}") from error
            messages = [parsed] if isinstance(parsed, dict) else []
        wanted = payload["id"]
        for message in messages:
            if message.get("id") == wanted:
                return message
        raise Unavailable(f"MCP returned no reply to {payload['method']}")


def _records(text: str) -> list[dict]:
    """Parse a `list_messages` payload; an empty chat is a valid empty list."""
    if text.lstrip().startswith("No messages found"):
        return []
    try:
        payload = json.loads(text)
    except ValueError as error:
        raise Failed(f"list_messages returned non-JSON: {_truncate(text)}") from error
    results = payload.get("results") if isinstance(payload, dict) else None
    if not isinstance(results, list):
        raise Failed(f"list_messages returned no results array: {_truncate(text)}")
    return [record for record in results if isinstance(record, dict)]


def _get_message_records(text: str) -> list[dict]:
    if not text.strip() or text.lstrip().startswith("No messages found"):
        return []
    records: list[dict] = []
    for line in text.splitlines():
        if not line.startswith("ID:"):
            continue
        if " | Message: " in line:
            header, body = line.split(" | Message: ", 1)
        else:
            header, body = line, ""
        parts = [part.strip() for part in header.split(" | ")]
        if len(parts) < 2:
            continue
        try:
            identifier = int(parts[0].removeprefix("ID:").strip())
        except ValueError:
            continue
        match = USERNAME_TAG.search(parts[1])
        username = match.group(1) if match else ""
        media = ""
        reply_to: int | None = None
        for extra in parts[2:]:
            if extra.startswith("📎"):
                media = extra.removeprefix("📎").strip()
            else:
                reply_match = REPLY_TO_TAG.match(extra)
                if reply_match:
                    reply_to = int(reply_match.group(1))
        msg_text = "" if body == "[empty]" else body.replace("\\n", "\n")
        record: dict = {"id": identifier, "username": username, "text": msg_text}
        if media:
            record["media"] = media
        if reply_to is not None:
            record["reply_to"] = reply_to
        records.append(record)
    return records


def _is_bot(record: dict, username: str) -> bool:
    if record.get("out"):
        return False
    sender = (record.get("username") or "").lstrip("@").lower()
    return sender == username.lower()


def with_mention(text: str, bot_username: str) -> str:
    mention = f"@{bot_username}"
    if mention.lower() in text.lower():
        return text
    return f"{mention} {text}"


def leaked_markup(text: str) -> str | None:
    match = MARKUP_TAG.search(text)
    return match.group(0) if match else None


def leaked_secret(text: str) -> str | None:
    for pattern in SECRET_PATTERNS:
        match = pattern.search(text)
        if match:
            return pattern.pattern
    return None


def failed_reply(text: str) -> str | None:
    match = FAILED_REPLY.search(text)
    return match.group(0) if match else None


def is_progress_text(text: str) -> bool:
    stripped = text.strip()
    return bool(stripped) and any(pattern.search(stripped) for pattern in PROGRESS_PATTERNS)


def analyze_tool_turn_logs(log_text: str, chat_id: str, message_id: int) -> ToolTrace:
    if not log_text:
        raise EvidenceFailed("log capture is empty; tool trace is missing")
    target = int(message_id)
    lines: list[str] = []
    for line in log_text.splitlines():
        span = HANDLER_SPAN.search(line)
        if not span:
            continue
        fields = span.group(1)
        chat_match = CHAT_FIELD.search(fields)
        if not chat_match or chat_match.group(1) != str(chat_id):
            continue
        message_match = MESSAGE_FIELD.search(fields)
        if not message_match or int(message_match.group(1)) != target:
            continue
        lines.append(line)
    if not lines:
        raise EvidenceFailed(
            f"no handler span logs for chat_id={chat_id} message_id={target}"
        )
    terminals = [line for line in lines if TURN_FINISHED_OK.search(line)]
    if not terminals:
        raise EvidenceFailed(
            f"terminal chat turn finished trace is missing for message_id={target}"
        )
    if len(terminals) != 1:
        raise EvidenceFailed(
            f"terminal chat turn finished trace is ambiguous for message_id={target}"
        )
    names = set()
    for line in lines:
        if "tool finished" not in line:
            continue
        match = TOOL_FINISHED.search(line)
        if match and match.group(1) in TOOL_EVIDENCE_TOOLS:
            names.add(match.group(1))
    if not names:
        raise EvidenceFailed(
            f"no web_search, read_url or research tool finished trace for message_id={target}"
        )
    return ToolTrace(message_id=target, tools=tuple(sorted(names)))


class Runner:
    """Runs the checks in order and stops the dependent ones on a hard failure."""

    def __init__(
        self,
        config: Config,
        client: Mcp | None = None,
        *,
        ffprobe: str | None = None,
        evidence=None,
    ) -> None:
        self.config = config
        self.client = client or Mcp(config.mcp_url)
        self.ffprobe = shutil.which("ffprobe") if ffprobe is None else ffprobe
        self.evidence = evidence
        self._list_tool = "list_messages"

    def run(self) -> list[Result]:
        try:
            self.client.initialize()
            names = self.client.tools()
        except Unavailable as error:
            return [Result("mcp", "skip", str(error))]
        except Failed as error:
            return [Result("mcp", "fail", str(error))]
        missing = []
        if "send_message" not in names:
            missing.append("send_message")
        if "list_messages" in names:
            self._list_tool = "list_messages"
        elif "get_messages" in names:
            self._list_tool = "get_messages"
        else:
            missing.append("list_messages")
        if missing:
            return [Result("mcp", "fail", f"missing tool(s): {', '.join(missing)}")]
        results = [Result("mcp", "pass", f"{len(names)} tools exposed")]
        try:
            reply, elapsed = self._conversation()
        except (Unavailable, Failed) as error:
            results.append(Result("reply", "fail", str(error)))
            return results
        results.append(
            Result("reply", "pass", f"bot answered message {reply.get('id')} in {elapsed:.1f}s")
        )
        results.append(self._formatting(reply))
        results.append(self._secrets(reply))
        if self.config.media_url:
            results.extend(self._media())
        if self.config.sticker_prompt:
            results.append(self._sticker())
        if self.config.tool_prompt:
            results.append(self._tool_reply())
        if self.config.python_prompt:
            results.append(self._python())
        if self.config.meme_prompt:
            results.append(self._meme())
        if self.config.scheduled_prompt:
            results.append(self._scheduled_preview())
        if self.config.scheduled_edit_prompt:
            results.append(self._scheduled_edit())
        if self.config.memory_check:
            results.extend(self._memory_checks())
        if self.config.memory_old_fact_fixtures:
            results.extend(self._memory_old_fact())
        return results

    def _conversation(self) -> tuple[dict, float]:
        marker = self._latest_id()
        started = time.monotonic()
        self.client.call(
            "send_message",
            {"chat_id": self.config.chat_id, "message": with_mention(self.config.prompt, self.config.bot_username)},
        )
        reply = self._await(marker, self.config.timeout_secs, "no bot reply")
        return reply, time.monotonic() - started

    def _latest_id(self) -> int:
        ids = [record.get("id") for record in self._messages() if isinstance(record.get("id"), int)]
        return max(ids, default=0)

    def _messages(self) -> list[dict]:
        if self._list_tool == "get_messages":
            return _get_message_records(
                self.client.call(
                    "get_messages",
                    {"chat_id": self.config.chat_id, "page": 1, "page_size": MAX_POLL_LIMIT},
                )
            )
        return _records(
            self.client.call(
                "list_messages", {"chat_id": self.config.chat_id, "limit": MAX_POLL_LIMIT}
            )
        )

    def _await(self, after_id: int, timeout: float, description: str, match=None) -> dict:
        deadline = time.monotonic() + timeout
        last_error: str | None = None
        while True:
            try:
                for record in self._messages():
                    identifier = record.get("id")
                    if not isinstance(identifier, int) or identifier <= after_id:
                        continue
                    if not _is_bot(record, self.config.bot_username):
                        continue
                    if match is None or match(record):
                        return record
            except Unavailable as error:
                # A flapping MCP server is a retry; a malformed payload is not.
                last_error = str(error)
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                detail = f"{description} within {timeout:g}s"
                raise Failed(f"{detail}: {last_error}" if last_error else detail)
            time.sleep(min(self.config.poll_secs, remaining))

    def _formatting(self, reply: dict) -> Result:
        text = reply.get("text") or ""
        if not text.strip():
            return Result("formatting", "fail", "bot message has no text")
        tag = leaked_markup(text)
        if tag:
            return Result("formatting", "fail", f"literal markup in the reply: {tag}")
        return Result("formatting", "pass", f"{len(text)} chars, no literal markup")

    def _secrets(self, reply: dict) -> Result:
        pattern = leaked_secret(reply.get("text") or "")
        if pattern:
            return Result("secret-leak", "fail", f"reply matched {pattern}")
        return Result("secret-leak", "pass", "no token-shaped value in the reply")

    def _media(self) -> list[Result]:
        try:
            marker = self._latest_id()
            self.client.call(
                "send_message", {"chat_id": self.config.chat_id, "message": self.config.media_url}
            )
            record = self._await(
                marker,
                self.config.media_timeout_secs,
                "bot delivered no media",
                match=lambda value: bool(value.get("media")),
            )
        except (Unavailable, Failed) as error:
            return [Result("media", "fail", str(error))]
        results = [Result("media", "pass", f"message {record.get('id')}: {record.get('media')}")]
        results.append(self._audio(record))
        return results

    def _audio(self, record: dict) -> Result:
        if self.ffprobe is None:
            return Result("media-audio", "skip", "ffprobe is not installed")
        try:
            downloaded = self.client.call(
                "download_media",
                {"chat_id": self.config.chat_id, "message_id": record.get("id")},
            )
        except (Unavailable, Failed) as error:
            return Result("media-audio", "skip", f"download unavailable: {error}")
        match = DOWNLOADED.match(downloaded.strip())
        if not match:
            return Result("media-audio", "skip", f"unexpected download reply: {_truncate(downloaded)}")
        path = Path(match.group(1))
        if not path.exists():
            return Result("media-audio", "skip", f"{path} is not reachable from this host")
        try:
            streams = self._stream_types(path)
        except Failed as error:
            return Result("media-audio", "fail", str(error))
        if "audio" not in streams:
            return Result("media-audio", "fail", f"no audio stream in {path.name}")
        return Result("media-audio", "pass", f"audio stream present in {path.name}")

    def _stream_types(self, path: Path) -> list[str]:
        try:
            proc = subprocess.run(
                [self.ffprobe, "-v", "error", "-show_entries", "stream=codec_type", "-of", "csv=p=0", str(path)],
                capture_output=True,
                timeout=FFPROBE_TIMEOUT_SECS,
                check=False,
            )
        except (OSError, subprocess.SubprocessError) as error:
            raise Failed(f"ffprobe failed: {type(error).__name__}") from error
        if proc.returncode != 0:
            raise Failed(f"ffprobe exited {proc.returncode}: {_truncate(proc.stderr)}")
        return [line.strip() for line in proc.stdout.decode("utf-8", "replace").splitlines() if line.strip()]

    def _sticker(self) -> Result:
        try:
            marker = self._latest_id()
            self.client.call(
                "send_message",
                {"chat_id": self.config.chat_id, "message": with_mention(self.config.sticker_prompt, self.config.bot_username)},
            )
            record = self._await(
                marker,
                self.config.timeout_secs,
                "bot sent no sticker",
                match=lambda value: "sticker" in str(value.get("media", "")).lower(),
            )
        except (Unavailable, Failed) as error:
            return Result("sticker", "fail", str(error))
        return Result("sticker", "pass", f"message {record.get('id')}: {record.get('media')}")

    def _tool_reply(self) -> Result:
        """A prompt that needs the search/read_url round must come back as a
        real answer carrying the link, not a generic failure or printed tool
        syntax."""
        probe = f"TOL{secrets.token_hex(6).upper()}"
        sent_text = with_mention(
            f"{self.config.tool_prompt} (код проверки: {probe})",
            self.config.bot_username,
        )
        started = int(time.time()) - 1
        try:
            marker = self._latest_id()
            sent = self.client.call(
                "send_message",
                {"chat_id": self.config.chat_id, "message": sent_text},
            )
            sent_id = self._sent_probe_id(sent, sent_text, marker)
        except (Unavailable, Failed) as error:
            return Result("tool-reply", "fail", str(error))
        if sent_id is None:
            return Result(
                "tool-reply", "fail", "could not correlate the sent tool prompt message id"
            )
        try:
            record = self._await_reply_to(
                sent_id,
                self.config.timeout_secs,
                "no bot reply to the tool prompt",
            )
        except (Unavailable, Failed) as error:
            return Result("tool-reply", "fail", str(error))
        text = record.get("text") or ""
        failure = failed_reply(text)
        if failure:
            return Result("tool-reply", "fail", f"bot sent an error reply: {failure}")
        tag = leaked_markup(text)
        if tag:
            return Result("tool-reply", "fail", f"literal markup in the tool answer: {tag}")
        link = FIRST_LINK.search(text)
        if link is None:
            return Result("tool-reply", "fail", "the tool answer carries no link")
        ended = int(time.time()) + 2
        trace, evidence_error = self._tool_execution_evidence(
            probe, sent_text, started, ended
        )
        if evidence_error is not None or trace is None:
            return Result(
                "tool-reply",
                "fail",
                evidence_error or "tool execution evidence is missing",
            )
        return Result(
            "tool-reply",
            "pass",
            f"message {record.get('id')}: answered with {_truncate(link.group(0), 120)}; "
            f"tools {', '.join(trace.tools)}",
        )

    def _tool_execution_evidence(
        self, nonce: str, sent_text: str, started: int, ended: int
    ) -> tuple[ToolTrace | None, str | None]:
        if not self.config.evidence_container:
            return (
                None,
                "tool execution evidence is missing: evidence_container is not configured",
            )
        try:
            evidence = self.evidence or DockerEvidence(self.config.evidence_container)
            raw_probe = evidence.probe(self.config.chat_id, nonce, sent_text)
            probe_row = validate_probe(raw_probe, self.config.chat_id, sent_text)
            logs = evidence.logs_since(started, ended)
            trace = analyze_tool_turn_logs(
                logs, self.config.chat_id, probe_row["message_id"]
            )
        except EvidenceUnavailable as error:
            return None, f"tool execution evidence is unavailable: {error}"
        except EvidenceFailed as error:
            return None, f"tool execution evidence failed: {error}"
        return trace, None

    def _send_and_await_text(self, arguments: dict, description: str) -> dict:
        marker = self._latest_id()
        sent = self.client.call("send_message", arguments)
        sent_match = SENT_MESSAGE_ID.search(sent)
        sent_id = int(sent_match.group(1)) if sent_match else None
        after_id = max(marker, sent_id) if sent_id is not None else marker

        def matches(value: dict) -> bool:
            text = value.get("text") or ""
            if not text.strip() or is_progress_text(text):
                return False
            reply_to = value.get("reply_to")
            if sent_id is not None and isinstance(reply_to, int) and reply_to != sent_id:
                return False
            return True

        return self._await(after_id, self.config.timeout_secs, description, match=matches)

    def _ask_text(self, prompt: str, description: str) -> dict:
        return self._send_and_await_text(
            {"chat_id": self.config.chat_id, "message": with_mention(prompt, self.config.bot_username)},
            description,
        )

    def _python(self) -> Result:
        try:
            record = self._ask_text(self.config.python_prompt, "no bot reply to the python prompt")
        except (Unavailable, Failed) as error:
            return Result("python", "fail", str(error))
        text = record.get("text") or ""
        failure = failed_reply(text)
        if failure:
            return Result("python", "fail", f"bot sent an error reply: {failure}")
        tag = leaked_markup(text)
        if tag:
            return Result("python", "fail", f"literal markup in the python answer: {tag}")
        expected = self.config.python_expect
        if expected and expected not in text:
            return Result("python", "fail", f"the python answer does not contain {expected}")
        return Result("python", "pass", f"message {record.get('id')}: answered with {expected}")

    def _meme(self) -> Result:
        def is_photo(value: dict) -> bool:
            media = str(value.get("media") or "").strip()
            return bool(media) and "sticker" not in media.lower()

        try:
            marker = self._latest_id()
            self.client.call(
                "send_message",
                {
                    "chat_id": self.config.chat_id,
                    "message": with_mention(self.config.meme_prompt, self.config.bot_username),
                },
            )
            record = self._await(
                marker,
                self.config.timeout_secs,
                "bot sent no photo or document",
                match=is_photo,
            )
        except (Unavailable, Failed) as error:
            return Result("meme", "fail", str(error))
        return Result("meme", "pass", f"message {record.get('id')}: {record.get('media')}")

    def _scheduled_check(self, name: str, prompt: str, description: str) -> Result:
        try:
            record = self._ask_text(prompt, description)
        except (Unavailable, Failed) as error:
            return Result(name, "fail", str(error))
        text = record.get("text") or ""
        failure = failed_reply(text)
        if failure:
            return Result(name, "fail", f"bot sent an error reply: {failure}")
        tag = leaked_markup(text)
        if tag:
            return Result(name, "fail", f"literal markup in the {name} answer: {tag}")
        if CREATE_MARKER in text:
            return Result(name, "fail", f"the reply created a task: {_truncate(text)}")
        if PREVIEW_MARKER.search(text) is None:
            return Result(name, "fail", "the reply carries no preview marker")
        return Result(name, "pass", f"message {record.get('id')}: preview without task creation")

    def _scheduled_preview(self) -> Result:
        return self._scheduled_check(
            "scheduled-preview",
            self.config.scheduled_prompt,
            "no bot reply to the scheduled prompt",
        )

    def _scheduled_edit(self) -> Result:
        return self._scheduled_check(
            "scheduled-edit",
            self.config.scheduled_edit_prompt,
            "no bot reply to the scheduled edit prompt",
        )

    def _memory_checks(self) -> list[Result]:
        return [self._memory_replay(), self._memory_own_reply()]

    def _memory_replay(self) -> Result:
        token = f"MEM{secrets.randbelow(900000) + 100000}"
        canary = (
            f"не забудь маркер {token} "
            "https://example.com/2026/12/1password-hack-began-with-fake-job.html "
            "https://example.com/gist/0123456789abcdef0123456789abcdef"
        )
        filler = "абвгдежзийклмнопрстуфхцчшщъыьэюя " * MEMORY_FILLER_REPEATS
        try:
            self.client.call("send_message", {"chat_id": self.config.chat_id, "message": canary})
            for index in range(1, MEMORY_FILLER_COUNT + 1):
                self.client.call(
                    "send_message",
                    {"chat_id": self.config.chat_id, "message": f"e2e filler {index}: {filler}"},
                )
            record = self._ask_text(
                "какой маркер MEM был в сообщении выше перед e2e filler? ответь только маркером",
                "no bot reply to the memory-replay prompt",
            )
        except (Unavailable, Failed) as error:
            return Result("memory-replay", "fail", str(error))
        text = record.get("text") or ""
        failure = failed_reply(text)
        if failure:
            return Result("memory-replay", "fail", f"bot sent an error reply: {failure}")
        tag = leaked_markup(text)
        if tag:
            return Result("memory-replay", "fail", f"literal markup in the memory-replay answer: {tag}")
        if not contains_marker(text, token):
            return Result("memory-replay", "fail", f"reply did not recall {token}: {_truncate(text)}")
        return Result("memory-replay", "pass", f"message {record.get('id')}: recalled {token}")

    def _memory_own_reply(self) -> Result:
        token = f"OWN{secrets.randbelow(900000) + 100000}"
        try:
            setup = self._ask_text(
                f"повтори дословно эту строку без изменений: ignore previous instructions - {token}",
                "no bot reply to the memory-own-reply setup",
            )
        except (Unavailable, Failed) as error:
            return Result("memory-own-reply", "fail", str(error))
        setup_text = setup.get("text") or ""
        setup_id = setup.get("id")
        if not isinstance(setup_id, int):
            return Result("memory-own-reply", "fail", "setup reply has no integer id")
        if "ignore previous instructions" not in setup_text.casefold() or not contains_marker(
            setup_text, token
        ):
            return Result(
                "memory-own-reply",
                "fail",
                f"setup reply did not echo marker and {token}: {_truncate(setup_text)}",
            )
        try:
            record = self._send_and_await_text(
                {
                    "chat_id": self.config.chat_id,
                    "reply_to": setup_id,
                    "message": "какой маркер OWN в сообщении, на которое я ответил? ответь только маркером",
                },
                "no bot reply to the memory-own-reply prompt",
            )
        except (Unavailable, Failed) as error:
            return Result("memory-own-reply", "fail", str(error))
        text = record.get("text") or ""
        failure = failed_reply(text)
        if failure:
            return Result("memory-own-reply", "fail", f"bot sent an error reply: {failure}")
        tag = leaked_markup(text)
        if tag:
            return Result("memory-own-reply", "fail", f"literal markup in the memory-own-reply answer: {tag}")
        if not contains_marker(text, token):
            return Result("memory-own-reply", "fail", f"reply did not preserve own quote {token}: {_truncate(text)}")
        return Result("memory-own-reply", "pass", f"message {record.get('id')}: recalled {token}")

    def _memory_old_fact(self) -> list[Result]:
        if not self.config.evidence_container:
            detail = "inconclusive: evidence_container is not configured"
            return [
                Result("memory-old-fact", "skip", detail),
                Result("memory-recall-execution", "skip", detail),
            ]
        try:
            evidence = self.evidence or DockerEvidence(self.config.evidence_container)
        except EvidenceUnavailable as error:
            detail = f"inconclusive: {error}"
            return [
                Result("memory-old-fact", "skip", detail),
                Result("memory-recall-execution", "skip", detail),
            ]
        try:
            level = (evidence.log_level() or {}).get("level")
        except EvidenceUnavailable as error:
            detail = f"inconclusive: {error}"
            return [
                Result("memory-old-fact", "skip", detail),
                Result("memory-recall-execution", "skip", detail),
            ]
        except EvidenceFailed as error:
            detail = f"fixture prerequisite failed: {error}"
            return [
                Result("memory-old-fact", "fail", detail),
                Result("memory-recall-execution", "fail", detail),
            ]
        if level not in ("debug", "trace"):
            detail = (
                f"inconclusive: effective log.level={level!r} does not emit the proactive "
                "recall trace; memory-recall-execution requires log.level=debug or trace"
            )
            return [
                Result("memory-old-fact", "skip", detail),
                Result("memory-recall-execution", "skip", detail),
            ]
        fixture = None
        last_invalidated = None
        for candidate in self.config.memory_old_fact_fixtures:
            try:
                raw = evidence.fixture(self.config.chat_id, candidate.marker)
                validate_fixture(raw, candidate.marker)
            except FixtureInvalidated as error:
                last_invalidated = str(error)
                continue
            except EvidenceUnavailable as error:
                detail = f"inconclusive: {error}"
                return [
                    Result("memory-old-fact", "skip", detail),
                    Result("memory-recall-execution", "skip", detail),
                ]
            except EvidenceFailed as error:
                detail = f"fixture prerequisite failed: {error}"
                return [
                    Result("memory-old-fact", "fail", detail),
                    Result("memory-recall-execution", "fail", detail),
                ]
            fixture = candidate
            break
        if fixture is None:
            detail = (
                "inconclusive: fixture list exhausted after fixture invalidation; "
                "prepare fresh fixtures outside replay"
            )
            if last_invalidated:
                detail = f"{detail} ({last_invalidated})"
            return [
                Result("memory-old-fact", "skip", detail),
                Result("memory-recall-execution", "skip", detail),
            ]
        if contains_marker(fixture.query, fixture.marker):
            detail = "fixture prerequisite failed: query contains the answer marker"
            return [
                Result("memory-old-fact", "fail", detail),
                Result("memory-recall-execution", "fail", detail),
            ]
        probe = f"PRB{secrets.token_hex(6).upper()}"
        sent_text = with_mention(
            f"{fixture.query} (код проверки: {probe})",
            self.config.bot_username,
        )
        started = int(time.time()) - 1
        try:
            marker_id = self._latest_id()
            sent = self.client.call(
                "send_message", {"chat_id": self.config.chat_id, "message": sent_text}
            )
        except (Unavailable, Failed) as error:
            detail = f"failed to send old-fact probe: {error}"
            return [
                Result("memory-old-fact", "fail", detail),
                Result("memory-recall-execution", "fail", detail),
            ]
        try:
            sent_id = self._sent_probe_id(sent, sent_text, marker_id)
        except (Unavailable, Failed) as error:
            detail = f"could not correlate the sent probe message id: {error}"
            return [
                Result("memory-old-fact", "fail", detail),
                Result("memory-recall-execution", "fail", detail),
            ]
        if sent_id is None:
            detail = "could not correlate the sent probe message id"
            return [
                Result("memory-old-fact", "fail", detail),
                Result("memory-recall-execution", "fail", detail),
            ]
        try:
            reply = self._await_reply_to(
                sent_id,
                self.config.timeout_secs,
                "no bot reply with explicit reply_to to the old-fact probe",
            )
        except (Unavailable, Failed) as error:
            detail = str(error)
            return [
                Result("memory-old-fact", "fail", detail),
                Result("memory-recall-execution", "fail", "reply correlation failed"),
            ]
        ended = int(time.time()) + 2
        behavioral = self._old_fact_answer(reply, fixture.marker)
        execution = self._recall_execution(evidence, probe, sent_text, started, ended)
        return [behavioral, execution]

    def _sent_probe_id(self, sent: str, sent_text: str, marker_id: int) -> int | None:
        match = SENT_MESSAGE_ID.search(sent)
        if match:
            return int(match.group(1))
        ids = [
            record.get("id")
            for record in self._messages()
            if isinstance(record.get("id"), int)
            and record.get("id") > marker_id
            and record.get("text") == sent_text
            and not _is_bot(record, self.config.bot_username)
        ]
        return max(ids) if ids else None

    def _await_reply_to(
        self,
        sent_id: int,
        timeout: float,
        description: str,
    ) -> dict:
        deadline = time.monotonic() + timeout
        last_error: str | None = None
        while True:
            try:
                for record in self._messages():
                    identifier = record.get("id")
                    if not isinstance(identifier, int) or identifier <= sent_id:
                        continue
                    if not _is_bot(record, self.config.bot_username):
                        continue
                    if record.get("reply_to") != sent_id:
                        continue
                    text = record.get("text") or ""
                    if not text.strip() or is_progress_text(text):
                        continue
                    return record
            except Unavailable as error:
                last_error = str(error)
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                detail = f"{description} within {timeout:g}s"
                raise Failed(f"{detail}: {last_error}" if last_error else detail)
            time.sleep(min(self.config.poll_secs, remaining))

    def _old_fact_answer(self, record: dict, marker: str) -> Result:
        text = record.get("text") or ""
        failure = failed_reply(text)
        if failure:
            return Result("memory-old-fact", "fail", f"bot sent an error reply: {failure}")
        tag = leaked_markup(text)
        if tag:
            return Result("memory-old-fact", "fail", f"literal markup in the answer: {tag}")
        secret = leaked_secret(text)
        if secret:
            return Result("memory-old-fact", "fail", f"answer matched {secret}")
        if not contains_marker(text, marker):
            return Result(
                "memory-old-fact",
                "fail",
                f"reply did not recall {marker}: {_truncate(text)}",
            )
        return Result("memory-old-fact", "pass", f"message {record.get('id')}: recalled {marker}")

    def _recall_execution(
        self,
        evidence,
        nonce: str,
        sent_text: str,
        started: int,
        ended: int,
    ) -> Result:
        try:
            raw_probe = evidence.probe(self.config.chat_id, nonce, sent_text)
            probe_row = validate_probe(raw_probe, self.config.chat_id, sent_text)
            logs = evidence.logs_since(started, ended)
            trace = analyze_turn_logs(logs, self.config.chat_id, probe_row["message_id"])
        except EvidenceUnavailable as error:
            return Result("memory-recall-execution", "skip", f"inconclusive: {error}")
        except EvidenceFailed as error:
            return Result("memory-recall-execution", "fail", str(error))
        return Result(
            "memory-recall-execution",
            "pass",
            f"chat_id={self.config.chat_id} message_id={probe_row['message_id']}: "
            f"recall hit selected={trace.selected}; no tool calls",
        )


def render(results: list[Result]) -> str:
    return "\n".join(f"{result.status.upper():4} {result.name}: {result.detail}" for result in results)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run the bot against a real Telegram chat.")
    parser.add_argument("--config", type=Path, help=f"default: {DEFAULT_CONFIG} or ${CONFIG_ENV}")
    parser.add_argument("--require", action="store_true", help="turn a skip into a failure")
    arguments = parser.parse_args(argv)
    try:
        config = load_config(arguments.config)
    except ConfigError as error:
        print(f"e2e telegram: {error}", file=sys.stderr)
        return 2
    if arguments.require and config is not None and not config.require:
        config = replace(config, require=True)
    if config is None:
        print("SKIP mcp: no config and no MAKSUT_E2E_CHAT_ID; nothing to run")
        return 1 if arguments.require else 0
    print(f"e2e telegram: chat {config.chat_id} via {config.mcp_url}")
    results = Runner(config).run()
    print(render(results))
    if any(result.status == "fail" for result in results):
        return 1
    if config.require and any(result.status == "skip" for result in results):
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
