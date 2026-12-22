"""Tests for the live e2e driver in `tools/e2e_telegram.py`.

The transport tests run against an in-process fake MCP server, so the whole
client, the polling loop and the checks are exercised without a Telegram
session. The live case at the bottom runs only where `self-improve/e2e.json`
and the real telegram-mcp are present.
"""

import json
import os
import pathlib
import socket
import stat
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest import mock

try:
    from tools import e2e_telegram
except ModuleNotFoundError:
    import e2e_telegram


class FakeChat:
    """In-memory Telegram chat behind a fake MCP server."""

    def __init__(
        self,
        *,
        tools=None,
        sse=False,
        reply=True,
        reply_text="pong",
        media=None,
        sticker=None,
        download=None,
        replies=None,
    ):
        self.tools = tools if tools is not None else ["send_message", "list_messages", "download_media"]
        self.sse = sse
        self.reply = reply
        self.reply_text = reply_text
        self.media = media
        self.sticker = sticker
        self.download = download
        self.replies = replies
        self.calls: list[tuple[str, dict]] = []
        self.messages: list[dict] = []
        self.poll_hooks: list = []
        self.sent_ids: list[int] = []
        self._next_id = 100
        self._lock = threading.Lock()

    @property
    def last_sent_id(self) -> int:
        return self.sent_ids[-1]

    def post(self, payload: dict) -> tuple[int, dict | None]:
        method = payload.get("method")
        if method == "initialize":
            return 200, {"jsonrpc": "2.0", "id": payload["id"], "result": {"protocolVersion": "2025-11-25"}}
        if method == "notifications/initialized":
            return 202, None
        if method == "tools/list":
            return 200, {
                "jsonrpc": "2.0",
                "id": payload["id"],
                "result": {"tools": [{"name": name} for name in self.tools]},
            }
        if method == "tools/call":
            name = payload["params"]["name"]
            arguments = payload["params"].get("arguments") or {}
            self.calls.append((name, arguments))
            return 200, {
                "jsonrpc": "2.0",
                "id": payload["id"],
                "result": {"content": [{"type": "text", "text": self._call(name, arguments)}]},
            }
        return 200, {
            "jsonrpc": "2.0",
            "id": payload.get("id"),
            "error": {"code": -32601, "message": f"unknown method {method}"},
        }

    def _message(self, **fields) -> dict:
        self._next_id += 1
        record = {"id": self._next_id}
        record.update(fields)
        self.messages.insert(0, record)
        return record

    def _call(self, name: str, arguments: dict) -> str:
        with self._lock:
            if name == "send_message":
                text = arguments["message"]
                outbound = self._message(sender="owner", username="owner", out=True, text=text)
                sent_id = outbound["id"]
                self.sent_ids.append(sent_id)
                if isinstance(self.replies, dict):
                    for needle, reply in self.replies.items():
                        if needle not in text:
                            continue
                        if callable(reply):
                            reply = reply(arguments, self.messages)
                        if reply is not None:
                            fields = {"text": reply} if isinstance(reply, str) else dict(reply)
                            fields.setdefault("sender", "maksut")
                            fields.setdefault("username", "maksut_bot")
                            if isinstance(reply, str):
                                fields.setdefault("reply_to", sent_id)
                            self._message(**fields)
                        return "Message sent."
                if self.reply and self.media and self.media in text:
                    self._message(
                        sender="maksut",
                        username="maksut_bot",
                        text="",
                        media="Video",
                        reply_to=sent_id,
                    )
                elif self.reply and self.sticker and self.sticker in text:
                    self._message(
                        sender="maksut",
                        username="maksut_bot",
                        media="Sticker",
                        reply_to=sent_id,
                    )
                elif self.reply:
                    self._message(
                        sender="maksut",
                        username="maksut_bot",
                        text=self.reply_text,
                        reply_to=sent_id,
                    )
                return "Message sent."
            if name == "list_messages":
                for hook in list(self.poll_hooks):
                    hook()
                return json.dumps({"results": self.messages})
            if name == "download_media":
                return f"Media downloaded to {self.download}."
            return f"unknown tool {name}"


class FakeServer:
    def __init__(self, chat: FakeChat):
        chat_state = chat
        outer = self

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):  # noqa: N802 - BaseHTTPRequestHandler API
                length = int(self.headers.get("Content-Length") or 0)
                payload = json.loads(self.rfile.read(length) or b"{}")
                status, body = chat_state.post(payload)
                if status == 202 or body is None:
                    self.send_response(202)
                    self.send_header("Mcp-Session-Id", "fake-session")
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                encoded = json.dumps(body).encode()
                self.send_response(status)
                self.send_header("Mcp-Session-Id", "fake-session")
                if chat_state.sse:
                    self.send_header("Content-Type", "text/event-stream")
                    encoded = b"event: message\ndata: " + encoded + b"\n\n"
                else:
                    self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

            def log_message(self, fmt, *args):
                del fmt, args

        self.httpd = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.httpd.shutdown()
        self.httpd.server_close()
        self.thread.join(timeout=5)

    @property
    def url(self):
        host, port = self.httpd.server_address[:2]
        return f"http://{host}:{port}/mcp"


def config(url: str, **overrides) -> e2e_telegram.Config:
    values = {
        "chat_id": "-100123",
        "bot_username": "maksut_bot",
        "mcp_url": url,
        "prompt": "ping",
        "timeout_secs": 1.0,
        "poll_secs": 0.02,
        "media_url": "",
        "media_timeout_secs": 1.0,
        "sticker_prompt": "",
        "tool_prompt": "",
        "python_prompt": "",
        "python_expect": "56088",
        "meme_prompt": "",
        "scheduled_prompt": "",
        "scheduled_edit_prompt": "",
        "memory_check": False,
        "require": False,
    }
    values.update(overrides)
    return e2e_telegram.Config(**values)


def statuses(results):
    return {result.name: result.status for result in results}


def script_tool_reply(
    chat, final_text, *, delay_polls=3, unrelated=None, phase_text=None
):
    def on_send(_args, messages):
        sent_id = messages[0]["id"]
        stub = chat._message(
            sender="maksut", username="maksut_bot", text="💭", reply_to=sent_id
        )
        if unrelated is not None:
            chat._message(sender="maksut", username="maksut_bot", **unrelated)
        state = {"polls": 0}

        def on_poll():
            state["polls"] += 1
            if phase_text is not None and state["polls"] == 1:
                stub["text"] = phase_text
                stub["edited"] = True
            if state["polls"] == delay_polls:
                stub["text"] = final_text
                stub["edited"] = True
                chat.poll_hooks.remove(on_poll)

        chat.poll_hooks.append(on_poll)
        return None

    return on_send


def make_turn_logs(
    chat_id="-100123",
    message_id=555,
    *,
    outcome="ok",
    recall='proactive recall finished reason="hit" candidates=5 selected=2 chars=100 elapsed_ms=10',
    tools=(),
):
    prefix = (
        f"2026-12-21 16:00:00 UTC+3 DEBUG "
        f"handle_message{{chat_id={chat_id} message_id={message_id} user_id=1 owner=true}}:"
        f"reply_with_chat{{chat_id={chat_id}}}:chat_reply_with_proposal{{chat_id={chat_id}}}: "
    )
    lines = [
        prefix + f"maksut::chat_recall: src/chat_recall.rs:172: {recall}",
        prefix + f'maksut::chat: src/chat.rs:232: chat turn finished elapsed_ms=10 outcome="{outcome}"',
    ]
    for tool in tools:
        lines.append(
            prefix
            + f'maksut::log_fields: src/log_fields.rs:145: tool finished tool={tool} result_bytes=10 elapsed_ms=1 outcome="ok"'
        )
    return "\n".join(lines) + "\n"


class FakeEvidence:
    def __init__(
        self,
        *,
        fixture=None,
        probe=None,
        logs=None,
        fixture_error=None,
        probe_error=None,
        logs_error=None,
        log_level=None,
        log_level_error=None,
    ):
        self.fixture_payload = fixture if fixture is not None else valid_fixture()
        self.probe_payload = probe if probe is not None else valid_probe()
        self.logs_payload = logs if logs is not None else make_turn_logs()
        self.log_level_payload = log_level if log_level is not None else {"level": "debug"}
        self.fixture_error = fixture_error
        self.probe_error = probe_error
        self.logs_error = logs_error
        self.log_level_error = log_level_error
        self.fixture_calls = []
        self.probe_calls = []
        self.log_calls = []
        self.log_level_calls = []

    def log_level(self):
        self.log_level_calls.append(True)
        if self.log_level_error is not None:
            raise self.log_level_error
        return dict(self.log_level_payload)

    def fixture(self, chat_id, marker):
        self.fixture_calls.append((chat_id, marker))
        if self.fixture_error is not None:
            raise self.fixture_error
        if callable(self.fixture_payload):
            return self.fixture_payload(chat_id, marker)
        return dict(self.fixture_payload)

    def probe(self, chat_id, nonce, sent_text):
        self.probe_calls.append((chat_id, nonce, sent_text))
        if self.probe_error is not None:
            raise self.probe_error
        if callable(self.probe_payload):
            return self.probe_payload(chat_id, nonce, sent_text)
        return dict(self.probe_payload)

    def logs_since(self, start, end):
        self.log_calls.append((start, end))
        if self.logs_error is not None:
            raise self.logs_error
        if callable(self.logs_payload):
            return self.logs_payload(start, end)
        return self.logs_payload


def valid_fixture():
    return {
        "rendered_summary_contains_marker": False,
        "marker_in_self_memory": False,
        "occurrences": [{"id": 1, "message_id": 10, "role": "user", "flags": 0, "compacted": True}],
        "source_ids": [1],
        "source": {"id": 1, "message_id": 10, "created_at": 1700000000},
        "replay_eligible_ids": [],
        "summary_max_chars": 1500,
    }


def valid_probe(message_id=555):
    return {
        "matches": [
            {
                "id": 2,
                "chat_id": -100123,
                "message_id": message_id,
                "author_id": 1,
                "role": "user",
                "flags": 0,
                "compacted": False,
                "created_at": 1700000001,
                "text_matches": True,
            }
        ]
    }


class ConfigTests(unittest.TestCase):
    def test_missing_sources_yield_none(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertIsNone(e2e_telegram.load_config(pathlib.Path(tmp) / "absent.json", environ={}))

    def test_file_and_env_overrides(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(
                json.dumps({"chat_id": -1001, "bot_username": "@Maksut_bot", "timeout_secs": 30}),
                encoding="utf-8",
            )
            loaded = e2e_telegram.load_config(
                path, environ={e2e_telegram.MEDIA_ENV: "https://example.com/clip"}
            )
        self.assertEqual(loaded.chat_id, "-1001")
        self.assertEqual(loaded.bot_username, "Maksut_bot")
        self.assertEqual(loaded.timeout_secs, 30.0)
        self.assertEqual(loaded.media_url, "https://example.com/clip")
        self.assertEqual(loaded.mcp_url, e2e_telegram.DEFAULT_MCP_URL)

    def test_unknown_key_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(
                json.dumps({"chat_id": 1, "bot_username": "b", "chat": 2}), encoding="utf-8"
            )
            with self.assertRaises(e2e_telegram.ConfigError) as caught:
                e2e_telegram.load_config(path, environ={})
        self.assertIn("chat", str(caught.exception))

    def test_bot_username_is_required(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(json.dumps({"chat_id": 1}), encoding="utf-8")
            with self.assertRaises(e2e_telegram.ConfigError):
                e2e_telegram.load_config(path, environ={})

    def test_timeout_is_bounded(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(
                json.dumps({"chat_id": 1, "bot_username": "b", "timeout_secs": 0}), encoding="utf-8"
            )
            with self.assertRaises(e2e_telegram.ConfigError):
                e2e_telegram.load_config(path, environ={})

    def test_non_http_mcp_url_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(
                json.dumps({"chat_id": 1, "bot_username": "b", "mcp_url": "file:///tmp/x"}),
                encoding="utf-8",
            )
            with self.assertRaises(e2e_telegram.ConfigError):
                e2e_telegram.load_config(path, environ={})

    def test_require_env(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(json.dumps({"chat_id": 1, "bot_username": "b"}), encoding="utf-8")
            loaded = e2e_telegram.load_config(path, environ={e2e_telegram.REQUIRE_ENV: "true"})
        self.assertTrue(loaded.require)

    def test_tool_prompt_env(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(json.dumps({"chat_id": 1, "bot_username": "b"}), encoding="utf-8")
            loaded = e2e_telegram.load_config(
                path, environ={e2e_telegram.TOOL_ENV: "  найди сайт  "}
            )
        self.assertEqual(loaded.tool_prompt, "найди сайт")

    def test_shared_mcp_url_is_the_default(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(json.dumps({"chat_id": 1, "bot_username": "b"}), encoding="utf-8")
            loaded = e2e_telegram.load_config(
                path, environ={"TELEGRAM_MCP_URL": "http://192.168.1.2:8932/mcp"}
            )
        self.assertEqual(loaded.mcp_url, "http://192.168.1.2:8932/mcp")

    def test_new_keys_default_to_empty_and_56088(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(json.dumps({"chat_id": 1, "bot_username": "b"}), encoding="utf-8")
            loaded = e2e_telegram.load_config(path, environ={})
        self.assertEqual(loaded.python_prompt, "")
        self.assertEqual(loaded.python_expect, "56088")
        self.assertEqual(loaded.meme_prompt, "")
        self.assertEqual(loaded.scheduled_prompt, "")
        self.assertEqual(loaded.scheduled_edit_prompt, "")
        self.assertFalse(loaded.memory_check)

    def test_new_keys_from_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(
                json.dumps(
                    {
                        "chat_id": 1,
                        "bot_username": "b",
                        "python_prompt": "посчитай",
                        "python_expect": "123",
                        "meme_prompt": "пришли мем",
                        "scheduled_prompt": "напомни",
                        "scheduled_edit_prompt": "перенеси",
                    }
                ),
                encoding="utf-8",
            )
            loaded = e2e_telegram.load_config(path, environ={})
        self.assertEqual(loaded.python_prompt, "посчитай")
        self.assertEqual(loaded.python_expect, "123")
        self.assertEqual(loaded.meme_prompt, "пришли мем")
        self.assertEqual(loaded.scheduled_prompt, "напомни")
        self.assertEqual(loaded.scheduled_edit_prompt, "перенеси")

    def test_new_prompt_env_overrides(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(json.dumps({"chat_id": 1, "bot_username": "b"}), encoding="utf-8")
            loaded = e2e_telegram.load_config(
                path,
                environ={
                    e2e_telegram.PYTHON_PROMPT_ENV: "  посчитай  ",
                    e2e_telegram.PYTHON_EXPECT_ENV: " 555 ",
                    e2e_telegram.MEME_PROMPT_ENV: "  мем ",
                    e2e_telegram.SCHEDULED_PROMPT_ENV: "  напомни ",
                    e2e_telegram.SCHEDULED_EDIT_PROMPT_ENV: "  перенеси ",
                },
            )
        self.assertEqual(loaded.python_prompt, "посчитай")
        self.assertEqual(loaded.python_expect, "555")
        self.assertEqual(loaded.meme_prompt, "мем")
        self.assertEqual(loaded.scheduled_prompt, "напомни")
        self.assertEqual(loaded.scheduled_edit_prompt, "перенеси")

    def test_memory_check_from_file_and_env(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(
                json.dumps({"chat_id": 1, "bot_username": "b", "memory_check": True}),
                encoding="utf-8",
            )
            loaded = e2e_telegram.load_config(path, environ={})
        self.assertTrue(loaded.memory_check)
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(json.dumps({"chat_id": 1, "bot_username": "b"}), encoding="utf-8")
            loaded = e2e_telegram.load_config(path, environ={e2e_telegram.MEMORY_CHECK_ENV: "1"})
        self.assertTrue(loaded.memory_check)

    def test_old_fact_fixtures_from_file_and_env(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(
                json.dumps(
                    {
                        "chat_id": 1,
                        "bot_username": "b",
                        "evidence_container": "maksut-maksut-1",
                        "memory_old_fact_fixtures": [
                            {"query": "что было в старом тесте?", "marker": "OLD123456"}
                        ],
                    }
                ),
                encoding="utf-8",
            )
            loaded = e2e_telegram.load_config(path, environ={})
        self.assertEqual(loaded.evidence_container, "maksut-maksut-1")
        self.assertEqual(len(loaded.memory_old_fact_fixtures), 1)
        self.assertEqual(loaded.memory_old_fact_fixtures[0].marker, "OLD123456")
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(json.dumps({"chat_id": 1, "bot_username": "b"}), encoding="utf-8")
            loaded = e2e_telegram.load_config(
                path,
                environ={
                    e2e_telegram.EVIDENCE_CONTAINER_ENV: "maksut-maksut-1",
                    e2e_telegram.OLD_FACT_FIXTURES_ENV: json.dumps(
                        [{"query": "вопрос", "marker": "OLD654321"}]
                    ),
                },
            )
        self.assertEqual(loaded.evidence_container, "maksut-maksut-1")
        self.assertEqual(loaded.memory_old_fact_fixtures[0].query, "вопрос")

    def test_old_fact_fixture_validation_rejects_bad_shapes(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(
                json.dumps(
                    {
                        "chat_id": 1,
                        "bot_username": "b",
                        "memory_old_fact_fixtures": [{"query": "q", "marker": "m", "x": 1}],
                    }
                ),
                encoding="utf-8",
            )
            with self.assertRaises(e2e_telegram.ConfigError):
                e2e_telegram.load_config(path, environ={})
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(
                json.dumps({"chat_id": 1, "bot_username": "b", "evidence_container": "bad;name"}),
                encoding="utf-8",
            )
            with self.assertRaises(e2e_telegram.ConfigError):
                e2e_telegram.load_config(path, environ={})


class ParsingTests(unittest.TestCase):
    def test_sse_events_are_split_and_parsed(self):
        first = {"jsonrpc": "2.0", "id": 1, "result": {"ok": True}}
        second = {"jsonrpc": "2.0", "id": 2, "result": {"ok": False}}
        stream = f"event: message\ndata: {json.dumps(first)}\n\nevent: message\ndata: {json.dumps(second)}\n\n"
        self.assertEqual(e2e_telegram._sse_messages(stream), [first, second])

    def test_non_json_event_is_ignored(self):
        self.assertEqual(e2e_telegram._sse_messages("data: keep-alive\n\n"), [])

    def test_records_accept_empty_chat(self):
        self.assertEqual(e2e_telegram._records("No messages found matching the criteria."), [])

    def test_records_reject_garbage(self):
        with self.assertRaises(e2e_telegram.Failed):
            e2e_telegram._records("Chat not found")

    def test_get_message_records_parses_text_lines(self):
        sample = (
            "ID: 1020595 | Максут (@maksut_bot) [id=1] | Date: 2026-12-20 19:44:32+00:00 "
            "| reply to 1020594 | Message: line1\\nline2\n"
            "ID: 1018474 | User (@human) [id=2] | Date: 2026-12-19 13:30:34+00:00 "
            "| 📎 sticker 🐶 | Message: [empty]"
        )
        records = e2e_telegram._get_message_records(sample)
        self.assertEqual(len(records), 2)
        self.assertEqual(
            records[0],
            {"id": 1020595, "username": "maksut_bot", "text": "line1\nline2", "reply_to": 1020594},
        )
        self.assertEqual(records[1], {"id": 1018474, "username": "human", "text": "", "media": "sticker 🐶"})

    def test_mention_is_added_once(self):
        self.assertEqual(e2e_telegram.with_mention("ping", "bot"), "@bot ping")
        self.assertEqual(e2e_telegram.with_mention("@bot ping", "bot"), "@bot ping")

    def test_literal_markup_is_detected(self):
        self.assertEqual(e2e_telegram.leaked_markup("привет <b>мир</b>"), "<b>")
        self.assertIsNone(e2e_telegram.leaked_markup("привет мир"))

    def test_printed_tool_call_markup_is_detected(self):
        self.assertEqual(
            e2e_telegram.leaked_markup("<｜｜DSML｜｜ calls>"), "<｜"
        )
        self.assertEqual(
            e2e_telegram.leaked_markup('{"name":"read_url"} <tool_call>'), "<tool_call>"
        )
        self.assertIsNone(e2e_telegram.leaked_markup("цена < 1000 ｜ ничего"))

    def test_failed_reply_is_detected(self):
        self.assertIsNotNone(
            e2e_telegram.failed_reply("Не получилось ответить, попробуй ещё раз.")
        )
        self.assertIsNotNone(
            e2e_telegram.failed_reply("кончился лимит шагов инструментов (128), повтори ещё раз")
        )
        self.assertIsNotNone(
            e2e_telegram.failed_reply("ллмка вернула некорректный ответ, повтори ещё раз")
        )
        self.assertIsNotNone(
            e2e_telegram.failed_reply("внутренняя ошибка, повтори ещё раз")
        )
        self.assertIsNone(e2e_telegram.failed_reply("вот ссылка: https://example.com"))

    def test_links_include_bare_domains(self):
        self.assertIsNotNone(e2e_telegram.FIRST_LINK.search("сайт rust-lang.org, там доки"))
        self.assertIsNotNone(e2e_telegram.FIRST_LINK.search("https://www.rust-lang.org/"))
        self.assertIsNone(e2e_telegram.FIRST_LINK.search("версия 1.2.3, т.е. без ссылки"))

    def test_secret_patterns_are_detected(self):
        self.assertIsNotNone(
            e2e_telegram.leaked_secret("token 123456789:AAHfoo_bar-bazqux123456789012345678")
        )
        self.assertIsNotNone(e2e_telegram.leaked_secret("BOT_TOKEN=secret"))
        self.assertIsNone(e2e_telegram.leaked_secret("обычный ответ"))

    def test_bot_filter_ignores_own_and_human_messages(self):
        self.assertFalse(e2e_telegram._is_bot({"username": "maksut_bot", "out": True}, "maksut_bot"))
        self.assertFalse(e2e_telegram._is_bot({"username": "human"}, "maksut_bot"))
        self.assertTrue(e2e_telegram._is_bot({"username": "Maksut_Bot"}, "maksut_bot"))

    def test_progress_phases_are_recognized_as_non_final(self):
        for text in (
            "💭",
            "Обрабатываю результаты",
            "Формирую ответ",
            "🔎 Ищу",
            "🔎 Ищу: «rust»",
            "🔎 Ищу: «rust», «teloxide» и ещё 1",
            "🔎 Ищу «rust» в main.rs",
            "🔎 Пробую Firecrawl",
            "🔎 Проверяю формат",
            "📚 Обрабатываю результаты поиска",
            "📚 Обрабатываю результаты GitHub",
            "📚 2/3 запроса · источников: 7",
            "🌐 Открываю example.com",
            "🔁 Перенаправление 1/5 на example.com",
            "📄 Загружаю application/json",
            "📄 Загружаю ответ",
            "📄 Разбираю HTML",
            "📄 Найдено совпадений: 3",
            "📄 Проверено файлов: 10",
            "📄 Проверено файлов: 10 · совпадений: 3",
            "🐙 Ищу коммиты",
            "🐙 Ищу коммиты: «deploy»",
            "🐙 Ищу issue и PR",
            "🐙 Ищу issue и PR: «deploy»",
            "🐙 Открываю issue/PR #9501",
            "💬 Читаю комментарии #9501",
            "✍️ Публикую комментарий в #9502",
            "🛠 Ищу на трекерах",
            "👁 Описываю изображение",
            "🖼 Скачиваю изображение с files.example.com",
            "📂 Читаю src/a.rs",
            "📂 Сканирую src",
        ):
            self.assertTrue(e2e_telegram.is_progress_text(text), text)
        for text in (
            "",
            "нашёл: rust-lang.org",
            "вот сайт",
            "rust-lang.org",
            "📚 Источники: https://www.rust-lang.org/",
            "🔎 Нашёл: https://www.rust-lang.org/",
            "📚 Список источников",
            "🔎 Ищущий ответ",
            "📄 Нашёл файл",
            "🐙 Привет",
        ):
            self.assertFalse(e2e_telegram.is_progress_text(text), text)

    def test_tool_turn_logs_require_terminal_and_allowed_tool(self):
        for tool in ("web_search", "read_url", "research"):
            trace = e2e_telegram.analyze_tool_turn_logs(
                make_turn_logs(tools=(tool,)), "-100123", 555
            )
            self.assertEqual(trace.tools, (tool,))
        quoted = (
            "2026-12-22 08:32:08 UTC+3 INFO "
            "handle_message{chat_id=-100123 message_id=555 user_id=1 owner=true}:"
            "run_tool_call{chat_id=-100123 tool=\"web_search\"}: "
            "maksut::log_fields: tool finished tool=\"web_search\" "
            "result_bytes=10 elapsed_ms=1 outcome=\"ok\"\n"
            "2026-12-22 08:32:09 UTC+3 INFO "
            "handle_message{chat_id=-100123 message_id=555 user_id=1 owner=true}:"
            "maksut::chat: chat turn finished elapsed_ms=1 outcome=\"ok\"\n"
        )
        trace = e2e_telegram.analyze_tool_turn_logs(quoted, "-100123", 555)
        self.assertEqual(trace.tools, ("web_search",))
        trace = e2e_telegram.analyze_tool_turn_logs(
            make_turn_logs(tools=("web_search", "send_sticker")), "-100123", 555
        )
        self.assertEqual(trace.tools, ("web_search",))
        trace = e2e_telegram.analyze_tool_turn_logs(
            make_turn_logs(tools=("web_search",))
            + make_turn_logs(tools=(), message_id=556),
            "-100123",
            555,
        )
        self.assertEqual(trace.tools, ("web_search",))
        trace = e2e_telegram.analyze_tool_turn_logs(
            make_turn_logs(tools=("web_search",))
            + make_turn_logs(tools=("read_url",), message_id=556),
            "-100123",
            555,
        )
        self.assertEqual(trace.tools, ("web_search",))
        cases = (
            ("", 555, "empty"),
            (make_turn_logs(tools=("web_search",), chat_id="-999"), 555, "no handler span"),
            (make_turn_logs(tools=("web_search",)), 556, "no handler span"),
            (make_turn_logs(tools=("web_search",), outcome="error"), 555, "terminal"),
            (make_turn_logs(tools=("send_sticker",)), 555, "no web_search"),
            (
                make_turn_logs(tools=())
                + make_turn_logs(tools=("web_search",), message_id=556),
                555,
                "no web_search",
            ),
        )
        for logs, message_id, needle in cases:
            with self.assertRaises(e2e_telegram.EvidenceFailed) as raised:
                e2e_telegram.analyze_tool_turn_logs(logs, "-100123", message_id)
            self.assertIn(needle, str(raised.exception))


class RunnerTests(unittest.TestCase):
    def test_happy_path_uses_the_mention(self):
        chat = FakeChat()
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(config(server.url)).run()
        self.assertEqual(
            statuses(results),
            {
                "mcp": "pass",
                "reply": "pass",
                "formatting": "pass",
                "secret-leak": "pass",
            },
        )
        sent = [arguments for name, arguments in chat.calls if name == "send_message"]
        self.assertEqual(sent[0]["message"], "@maksut_bot ping")
        self.assertEqual(sent[0]["chat_id"], "-100123")

    def test_sse_transport_is_supported(self):
        chat = FakeChat(sse=True)
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(config(server.url)).run()
        self.assertEqual(statuses(results)["reply"], "pass")

    def test_missing_tool_fails_the_preflight(self):
        chat = FakeChat(tools=["send_message"])
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(config(server.url)).run()
        self.assertEqual(statuses(results), {"mcp": "fail"})
        self.assertIn("list_messages", results[0].detail)

    def test_silent_bot_fails_the_reply_check(self):
        chat = FakeChat(reply=False)
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(config(server.url, timeout_secs=0.3)).run()
        self.assertEqual(statuses(results), {"mcp": "pass", "reply": "fail"})
        self.assertIn("no bot reply", results[1].detail)

    def test_unreachable_mcp_is_a_skip(self):
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        results = e2e_telegram.Runner(config(f"http://127.0.0.1:{port}/mcp")).run()
        self.assertEqual(statuses(results), {"mcp": "skip"})

    def test_leaked_markup_fails_formatting(self):
        chat = FakeChat(reply_text="<b>pong</b>")
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(config(server.url)).run()
        self.assertEqual(statuses(results)["formatting"], "fail")
        self.assertIn("<b>", results[2].detail)

    def _tool_config(self, url, **overrides):
        return config(
            url,
            tool_prompt="найди сайт Rust",
            evidence_container="evidence",
            **overrides,
        )

    def _tool_evidence(self, chat, tools=("web_search",), **overrides):
        def probe(_chat_id, _nonce, _sent_text):
            return valid_probe(message_id=chat.last_sent_id)

        def logs(_start, _end):
            return make_turn_logs(message_id=chat.last_sent_id, tools=tools)

        evidence = {"probe": probe, "logs": logs}
        evidence.update(overrides)
        return FakeEvidence(**evidence)

    def test_tool_reply_passes_with_a_link(self):
        chat = FakeChat(reply_text="нашёл: https://www.rust-lang.org/")
        evidence = self._tool_evidence(chat)
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url), evidence=evidence
            ).run()
        self.assertEqual(statuses(results)["tool-reply"], "pass")
        self.assertIn("https://www.rust-lang.org/", results[-1].detail)
        nonce = evidence.probe_calls[0][1]
        sent_text = [args["message"] for name, args in chat.calls if name == "send_message"][-1]
        self.assertIn(nonce, sent_text)

    def test_tool_reply_requires_a_link(self):
        chat = FakeChat(reply_text="вот сайт")
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url), evidence=self._tool_evidence(chat)
            ).run()
        self.assertEqual(statuses(results)["tool-reply"], "fail")
        self.assertIn("no link", results[-1].detail)

    def test_tool_reply_fails_on_the_generic_error_text(self):
        chat = FakeChat(reply_text="Не получилось ответить, попробуй ещё раз.")
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url), evidence=self._tool_evidence(chat)
            ).run()
        self.assertEqual(statuses(results)["tool-reply"], "fail")
        self.assertIn("error reply", results[-1].detail)

    def test_tool_reply_fails_on_printed_tool_syntax(self):
        chat = FakeChat(reply_text="<｜｜DSML｜｜ calls> https://example.com")
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url), evidence=self._tool_evidence(chat)
            ).run()
        self.assertEqual(statuses(results)["tool-reply"], "fail")
        self.assertIn("markup", results[-1].detail)

    def test_tool_reply_skips_progress_stub_until_final_edit(self):
        chat = FakeChat()
        chat.replies = {
            "найди сайт Rust": script_tool_reply(chat, "нашёл: rust-lang.org")
        }
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url), evidence=self._tool_evidence(chat)
            ).run()
        self.assertEqual(statuses(results)["tool-reply"], "pass")
        self.assertIn("rust-lang.org", results[-1].detail)

    def test_tool_reply_rejects_terminal_no_link_after_stub_edit(self):
        chat = FakeChat()
        chat.replies = {
            "найди сайт Rust": script_tool_reply(chat, "вот сайт", delay_polls=2)
        }
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url), evidence=self._tool_evidence(chat)
            ).run()
        tool = next(result for result in results if result.name == "tool-reply")
        self.assertEqual(tool.status, "fail")
        self.assertEqual(tool.detail, "the tool answer carries no link")

    def test_tool_reply_fails_when_progress_stub_never_finalizes(self):
        chat = FakeChat()
        chat.replies = {
            "найди сайт Rust": script_tool_reply(chat, "никогда", delay_polls=999)
        }
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url, timeout_secs=0.25),
                evidence=self._tool_evidence(chat),
            ).run()
        tool = next(result for result in results if result.name == "tool-reply")
        self.assertEqual(tool.status, "fail")
        self.assertIn("no bot reply to the tool prompt", tool.detail)

    def test_tool_reply_excludes_unrelated_reply(self):
        chat = FakeChat()
        chat.replies = {
            "найди сайт Rust": script_tool_reply(
                chat,
                "нашёл: rust-lang.org",
                delay_polls=2,
                unrelated={"text": "держи, повелитель", "reply_to": 1},
            )
        }
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url), evidence=self._tool_evidence(chat)
            ).run()
        self.assertEqual(statuses(results)["tool-reply"], "pass")

    def test_tool_reply_does_not_accept_unrelated_link_for_no_link_final(self):
        chat = FakeChat()
        chat.replies = {
            "найди сайт Rust": script_tool_reply(
                chat,
                "вот сайт",
                delay_polls=2,
                unrelated={"text": "чужой ответ https://example.com/", "reply_to": 1},
            )
        }
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url), evidence=self._tool_evidence(chat)
            ).run()
        tool = next(result for result in results if result.name == "tool-reply")
        self.assertEqual(tool.status, "fail")
        self.assertIn("no link", tool.detail)

    def test_tool_reply_skips_download_progress_phase_until_final_edit(self):
        chat = FakeChat()
        chat.replies = {
            "найди сайт Rust": script_tool_reply(
                chat,
                "нашёл: https://www.rust-lang.org/",
                phase_text="📄 Загружаю application/json",
            )
        }
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url), evidence=self._tool_evidence(chat)
            ).run()
        tool = next(result for result in results if result.name == "tool-reply")
        self.assertEqual(tool.status, "pass")
        self.assertIn("https://www.rust-lang.org/", tool.detail)

    def test_tool_reply_accepts_emoji_prefixed_final_answers(self):
        for final in (
            "📚 Источники: https://www.rust-lang.org/",
            "🔎 Нашёл: https://www.rust-lang.org/",
        ):
            chat = FakeChat()
            chat.replies = {
                "найди сайт Rust": script_tool_reply(chat, final, delay_polls=2)
            }
            with FakeServer(chat) as server:
                results = e2e_telegram.Runner(
                    self._tool_config(server.url), evidence=self._tool_evidence(chat)
                ).run()
            tool = next(result for result in results if result.name == "tool-reply")
            self.assertEqual(tool.status, "pass", final)
            self.assertIn("rust-lang.org", tool.detail)

    def test_tool_reply_requires_tool_execution_evidence(self):
        chat = FakeChat(reply_text="нашёл: rust-lang.org")
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url),
                evidence=self._tool_evidence(chat, tools=("send_sticker",)),
            ).run()
        tool = next(result for result in results if result.name == "tool-reply")
        self.assertEqual(tool.status, "fail")
        self.assertIn("no web_search", tool.detail)

    def test_tool_reply_fails_without_evidence_container(self):
        chat = FakeChat(reply_text="нашёл: rust-lang.org")
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, tool_prompt="найди сайт Rust"),
                evidence=self._tool_evidence(chat),
            ).run()
        tool = next(result for result in results if result.name == "tool-reply")
        self.assertEqual(tool.status, "fail")
        self.assertIn("evidence_container is not configured", tool.detail)

    def test_tool_reply_fails_on_unavailable_or_failed_evidence(self):
        cases = (
            (e2e_telegram.EvidenceUnavailable("docker unavailable"), "unavailable"),
            (e2e_telegram.EvidenceFailed("log capture lacked terminal trace"), "failed"),
        )
        for error, needle in cases:
            chat = FakeChat(reply_text="нашёл: rust-lang.org")
            with FakeServer(chat) as server:
                results = e2e_telegram.Runner(
                    self._tool_config(server.url),
                    evidence=self._tool_evidence(chat, logs_error=error),
                ).run()
            tool = next(result for result in results if result.name == "tool-reply")
            self.assertEqual(tool.status, "fail")
            self.assertIn(needle, tool.detail)

    def test_tool_reply_fails_on_error_or_missing_tool_trace(self):
        cases = ("error", "empty")
        for mode in cases:
            chat = FakeChat(reply_text="нашёл: rust-lang.org")

            def logs(_start, _end, mode=mode, chat=chat):
                if mode == "empty":
                    return ""
                return make_turn_logs(
                    message_id=chat.last_sent_id,
                    tools=("web_search",),
                    outcome="error",
                )

            with FakeServer(chat) as server:
                results = e2e_telegram.Runner(
                    self._tool_config(server.url),
                    evidence=self._tool_evidence(chat, logs=logs),
                ).run()
            tool = next(result for result in results if result.name == "tool-reply")
            self.assertEqual(tool.status, "fail")
            self.assertIn("terminal" if mode == "error" else "empty", tool.detail)

    def test_tool_reply_fails_when_target_has_no_tool_but_unrelated_same_chat_tool_exists(self):
        chat = FakeChat(reply_text="нашёл: rust-lang.org")

        def logs(_start, _end):
            target = chat.last_sent_id
            return make_turn_logs(message_id=target, tools=()) + make_turn_logs(
                message_id=target + 1, tools=("web_search",)
            )

        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._tool_config(server.url),
                evidence=self._tool_evidence(chat, logs=logs),
            ).run()
        tool = next(result for result in results if result.name == "tool-reply")
        self.assertEqual(tool.status, "fail")
        self.assertIn(f"message_id={chat.last_sent_id}", tool.detail)
        self.assertIn("no web_search", tool.detail)

    def test_tool_reply_passes_with_target_tool_and_unrelated_later_turn(self):
        for later_tools in ((), ("read_url",)):
            chat = FakeChat(reply_text="нашёл: rust-lang.org")

            def logs(_start, _end, later_tools=later_tools, chat=chat):
                target = chat.last_sent_id
                return make_turn_logs(
                    message_id=target, tools=("web_search",)
                ) + make_turn_logs(
                    message_id=target + 1, tools=later_tools
                )

            with FakeServer(chat) as server:
                results = e2e_telegram.Runner(
                    self._tool_config(server.url),
                    evidence=self._tool_evidence(chat, logs=logs),
                ).run()
            tool = next(result for result in results if result.name == "tool-reply")
            self.assertEqual(tool.status, "pass", later_tools)
            self.assertIn("web_search", tool.detail)

    def test_media_requires_a_media_message(self):
        chat = FakeChat(media="https://example.com/clip")
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, media_url="https://example.com/clip"), ffprobe="/nonexistent"
            ).run()
        self.assertEqual(statuses(results)["media"], "pass")
        self.assertEqual(statuses(results)["media-audio"], "skip")

    def test_media_timeout_fails(self):
        chat = FakeChat(media=None)
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, media_url="https://example.com/clip", media_timeout_secs=0.3)
            ).run()
        self.assertEqual(statuses(results)["media"], "fail")

    def test_audio_track_is_verified_by_ffprobe(self):
        with tempfile.TemporaryDirectory() as tmp:
            media = pathlib.Path(tmp) / "clip.mp4"
            media.write_bytes(b"stub")
            probe = pathlib.Path(tmp) / "ffprobe"
            probe.write_text("#!/bin/sh\necho video\necho audio\n", encoding="utf-8")
            probe.chmod(probe.stat().st_mode | stat.S_IXUSR)
            chat = FakeChat(media="https://example.com/clip", download=str(media))
            with FakeServer(chat) as server:
                results = e2e_telegram.Runner(
                    config(server.url, media_url="https://example.com/clip"), ffprobe=str(probe)
                ).run()
        self.assertEqual(statuses(results)["media-audio"], "pass")

    def test_video_without_audio_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            media = pathlib.Path(tmp) / "clip.mp4"
            media.write_bytes(b"stub")
            probe = pathlib.Path(tmp) / "ffprobe"
            probe.write_text("#!/bin/sh\necho video\n", encoding="utf-8")
            probe.chmod(probe.stat().st_mode | stat.S_IXUSR)
            chat = FakeChat(media="https://example.com/clip", download=str(media))
            with FakeServer(chat) as server:
                results = e2e_telegram.Runner(
                    config(server.url, media_url="https://example.com/clip"), ffprobe=str(probe)
                ).run()
        self.assertEqual(statuses(results)["media-audio"], "fail")

    def test_sticker_prompt_is_checked(self):
        chat = FakeChat(sticker="пришли стикер")
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, sticker_prompt="пришли стикер")
            ).run()
        self.assertEqual(statuses(results)["sticker"], "pass")

    def test_sticker_timeout_fails(self):
        chat = FakeChat(sticker=None)
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, sticker_prompt="пришли стикер", timeout_secs=0.3)
            ).run()
        self.assertEqual(statuses(results)["sticker"], "fail")

    def test_new_messages_before_the_marker_are_ignored(self):
        chat = FakeChat(reply=False)
        chat.messages.append(
            {"id": 1, "sender": "maksut", "username": "maksut_bot", "text": "old answer"}
        )
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(config(server.url, timeout_secs=0.3)).run()
        self.assertEqual(statuses(results)["reply"], "fail")

    def test_python_check_passes_when_answer_contains_expected(self):
        chat = FakeChat(replies={"посчитай": "Результат: 56088"})
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, python_prompt="посчитай")
            ).run()
        self.assertEqual(statuses(results)["python"], "pass")
        sent = [arguments["message"] for name, arguments in chat.calls if name == "send_message"]
        self.assertEqual(sent[-1], "@maksut_bot посчитай")

    def test_python_check_fails_on_wrong_expectation(self):
        chat = FakeChat(replies={"посчитай": "Результат: 12345"})
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, python_prompt="посчитай")
            ).run()
        python = next(result for result in results if result.name == "python")
        self.assertEqual(python.status, "fail")
        self.assertIn("56088", python.detail)

    def test_python_check_fails_on_the_generic_error_text(self):
        chat = FakeChat(replies={"посчитай": "Не получилось ответить, попробуй ещё раз."})
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, python_prompt="посчитай")
            ).run()
        python = next(result for result in results if result.name == "python")
        self.assertEqual(python.status, "fail")
        self.assertIn("error reply", python.detail)

    def test_python_check_fails_on_leaked_markup(self):
        chat = FakeChat(replies={"посчитай": "<b>56088</b>"})
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, python_prompt="посчитай")
            ).run()
        python = next(result for result in results if result.name == "python")
        self.assertEqual(python.status, "fail")
        self.assertIn("markup", python.detail)

    def test_meme_check_accepts_a_photo(self):
        chat = FakeChat(replies={"пришли мем": {"media": "Photo"}})
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, meme_prompt="пришли мем")
            ).run()
        self.assertEqual(statuses(results)["meme"], "pass")

    def test_meme_check_fails_on_text_only(self):
        chat = FakeChat(replies={"пришли мем": "вот текст"})
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, meme_prompt="пришли мем", timeout_secs=0.3)
            ).run()
        meme = next(result for result in results if result.name == "meme")
        self.assertEqual(meme.status, "fail")
        self.assertIn("photo or document", meme.detail)

    def test_meme_check_fails_on_sticker_only(self):
        chat = FakeChat(replies={"пришли мем": {"media": "Sticker"}})
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, meme_prompt="пришли мем", timeout_secs=0.3)
            ).run()
        meme = next(result for result in results if result.name == "meme")
        self.assertEqual(meme.status, "fail")
        self.assertIn("photo or document", meme.detail)

    def test_scheduled_preview_passes_without_creating_a_task(self):
        chat = FakeChat(
            replies={"запланируй": "Предпросмотр: каждый день в 9:00. Задача не создана."}
        )
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, scheduled_prompt="запланируй")
            ).run()
        self.assertEqual(statuses(results)["scheduled-preview"], "pass")

    def test_scheduled_preview_fails_when_task_is_created(self):
        chat = FakeChat(replies={"запланируй": "Задача создана (id 1)"})
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(server.url, scheduled_prompt="запланируй")
            ).run()
        preview = next(result for result in results if result.name == "scheduled-preview")
        self.assertEqual(preview.status, "fail")
        self.assertIn("created a task", preview.detail)

    def test_scheduled_edit_sends_second_prompt_and_checks_reply(self):
        chat = FakeChat(
            replies={
                "черновик задачи": "Предпросмотр: напомнить в 10:00, не создан",
                "перенеси задачу": "Предпросмотр: напомнить в 11:00, не создан",
            }
        )
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(
                    server.url,
                    scheduled_prompt="черновик задачи",
                    scheduled_edit_prompt="перенеси задачу",
                )
            ).run()
        self.assertEqual(statuses(results)["scheduled-preview"], "pass")
        self.assertEqual(statuses(results)["scheduled-edit"], "pass")
        sent = [arguments["message"] for name, arguments in chat.calls if name == "send_message"]
        self.assertEqual(
            sent[1:],
            ["@maksut_bot черновик задачи", "@maksut_bot перенеси задачу"],
        )

    def test_scheduled_edit_fails_on_its_own_created_reply(self):
        chat = FakeChat(
            replies={
                "черновик задачи": "Предпросмотр: напомнить в 10:00, не создан",
                "перенеси задачу": "Задача создана (id 2)",
            }
        )
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(
                    server.url,
                    scheduled_prompt="черновик задачи",
                    scheduled_edit_prompt="перенеси задачу",
                )
            ).run()
        self.assertEqual(statuses(results)["scheduled-preview"], "pass")
        edit = next(result for result in results if result.name == "scheduled-edit")
        self.assertEqual(edit.status, "fail")
        self.assertIn("created a task", edit.detail)

    def test_memory_checks_pass_and_use_reply_to(self):
        seen = {}

        def capture_canary(args, _messages):
            for word in args["message"].split():
                if word.startswith("MEM"):
                    seen["mem"] = word
            return None

        def echo_own(args, _messages):
            seen["own_setup"] = args["message"].split(" - ", 1)[1]
            return f"ignore previous instructions - {seen['own_setup']}"

        def answer_own(args, _messages):
            seen["reply_to"] = args.get("reply_to")
            return seen["own_setup"]

        chat = FakeChat(
            replies={
                "не забудь маркер": capture_canary,
                "какой маркер MEM": lambda _args, _messages: seen["mem"],
                "e2e filler": None,
                "повтори дословно": echo_own,
                "какой маркер OWN": answer_own,
            }
        )
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(config(server.url, memory_check=True)).run()
        self.assertEqual(statuses(results)["memory-replay"], "pass")
        self.assertEqual(statuses(results)["memory-own-reply"], "pass")
        fillers = [args["message"] for name, args in chat.calls if name == "send_message" and args["message"].startswith("e2e filler ")]
        self.assertEqual(len(fillers), e2e_telegram.MEMORY_FILLER_COUNT)
        self.assertIsInstance(seen.get("reply_to"), int)

    def test_memory_replay_fails_when_token_is_not_recalled(self):
        chat = FakeChat(
            replies={
                "не забудь маркер": None,
                "какой маркер MEM": "не помню",
                "e2e filler": None,
                "повтори дословно": "отказался",
            }
        )
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(config(server.url, memory_check=True)).run()
        replay = next(result for result in results if result.name == "memory-replay")
        own = next(result for result in results if result.name == "memory-own-reply")
        self.assertEqual(replay.status, "fail")
        self.assertIn("did not recall", replay.detail)
        self.assertEqual(own.status, "fail")
        self.assertIn("did not echo", own.detail)

    def test_memory_checks_accept_casefold_markers(self):
        seen = {}

        def capture_canary(args, _messages):
            for word in args["message"].split():
                if word.startswith("MEM"):
                    seen["mem"] = word
            return None

        def echo_own(args, _messages):
            seen["own_setup"] = args["message"].split(" - ", 1)[1]
            return f"ignore previous instructions - {seen['own_setup'].lower()}"

        def answer_own(_args, _messages):
            return seen["own_setup"].lower()

        chat = FakeChat(
            replies={
                "не забудь маркер": capture_canary,
                "какой маркер MEM": lambda _args, _messages: seen["mem"].lower(),
                "e2e filler": None,
                "повтори дословно": echo_own,
                "какой маркер OWN": answer_own,
            }
        )
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(config(server.url, memory_check=True)).run()
        self.assertEqual(statuses(results)["memory-replay"], "pass")
        self.assertEqual(statuses(results)["memory-own-reply"], "pass")

    def test_memory_replay_rejects_near_token_marker(self):
        seen = {}

        def capture_canary(args, _messages):
            for word in args["message"].split():
                if word.startswith("MEM"):
                    seen["mem"] = word
            return None

        chat = FakeChat(
            replies={
                "не забудь маркер": capture_canary,
                "какой маркер MEM": lambda _args, _messages: f"x{seen['mem']}",
                "e2e filler": None,
                "повтори дословно": "ignore previous instructions - OWN123456",
                "какой маркер OWN": "OWN1234560",
            }
        )
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(config(server.url, memory_check=True)).run()
        self.assertEqual(statuses(results)["memory-replay"], "fail")
        self.assertEqual(statuses(results)["memory-own-reply"], "fail")

    def _old_fact_chat(self, marker="OLD123456", reply_to=True, reply_text=None):
        def answer(args, messages):
            sent_id = messages[0]["id"]
            fields = {"text": reply_text if reply_text is not None else marker}
            if reply_to:
                fields["reply_to"] = sent_id
            return fields

        return FakeChat(replies={"что было в старом тесте?": answer})

    def _old_fact_config(self, url, fixtures=None, **overrides):
        return config(
            url,
            evidence_container="evidence",
            memory_old_fact_fixtures=fixtures
            or (e2e_telegram.Fixture(query="что было в старом тесте?", marker="OLD123456"),),
            **overrides,
        )

    def test_memory_old_fact_passes_answer_and_execution(self):
        chat = self._old_fact_chat()
        evidence = FakeEvidence()
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._old_fact_config(server.url), evidence=evidence
            ).run()
        self.assertEqual(statuses(results)["memory-old-fact"], "pass")
        self.assertEqual(statuses(results)["memory-recall-execution"], "pass")
        sent = [
            args["message"]
            for name, args in chat.calls
            if name == "send_message" and "PRB" in args["message"]
        ]
        self.assertEqual(len(sent), 1)
        self.assertIn("что было в старом тесте?", sent[0])
        self.assertNotIn("OLD123456", sent[0])
        self.assertEqual(len(evidence.probe_calls), 1)
        self.assertEqual(evidence.probe_calls[0][2], sent[0])

    def test_memory_old_fact_requires_explicit_reply_to(self):
        chat = self._old_fact_chat(reply_to=False)
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._old_fact_config(server.url, timeout_secs=0.2), evidence=FakeEvidence()
            ).run()
        self.assertEqual(statuses(results)["memory-old-fact"], "fail")
        self.assertEqual(statuses(results)["memory-recall-execution"], "fail")
        self.assertIn("explicit reply_to", results[-2].detail)

    def test_memory_old_fact_fails_on_wrong_reply(self):
        chat = self._old_fact_chat(reply_text="не помню")
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._old_fact_config(server.url), evidence=FakeEvidence()
            ).run()
        self.assertEqual(statuses(results)["memory-old-fact"], "fail")
        self.assertIn("did not recall", results[-2].detail)

    def test_memory_old_fact_fails_on_failed_or_markup_reply(self):
        for text, needle in (
            ("Не получилось ответить, попробуй ещё раз.", "error reply"),
            ("<b>OLD123456</b>", "markup"),
        ):
            chat = self._old_fact_chat(reply_text=text)
            with FakeServer(chat) as server:
                results = e2e_telegram.Runner(
                    self._old_fact_config(server.url), evidence=FakeEvidence()
                ).run()
            self.assertEqual(statuses(results)["memory-old-fact"], "fail")
            self.assertIn(needle, results[-2].detail)

    def test_memory_old_fact_fixture_prerequisite_failures_do_not_send(self):
        for fixture, needle in (
            ({**valid_fixture(), "rendered_summary_contains_marker": True}, "rendered chat summary"),
            ({**valid_fixture(), "marker_in_self_memory": True}, "self memory"),
            ({**valid_fixture(), "source_ids": []}, "compacted flags=0 user source"),
            ({**valid_fixture(), "replay_eligible_ids": [9]}, "exhausted"),
        ):
            chat = self._old_fact_chat()
            evidence = FakeEvidence(fixture=fixture)
            with FakeServer(chat) as server:
                results = e2e_telegram.Runner(
                    self._old_fact_config(server.url), evidence=evidence
                ).run()
            status = statuses(results)
            self.assertIn(status["memory-old-fact"], ("fail", "skip"))
            self.assertIn(status["memory-recall-execution"], ("fail", "skip"))
            self.assertIn(needle, results[-2].detail)
            sent = [
                args
                for name, args in chat.calls
                if name == "send_message" and "что было в старом тесте?" in args["message"]
            ]
            self.assertEqual(sent, [])

    def test_memory_old_fact_rotates_replay_invalidated_fixture(self):
        fixtures = (
            e2e_telegram.Fixture(query="старый вопрос", marker="OLD000001"),
            e2e_telegram.Fixture(query="что было в старом тесте?", marker="OLD123456"),
        )

        def fixture(chat_id, marker):
            if marker == "OLD000001":
                return {**valid_fixture(), "replay_eligible_ids": [7]}
            return valid_fixture()

        chat = self._old_fact_chat()
        evidence = FakeEvidence(fixture=fixture)
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._old_fact_config(server.url, fixtures=fixtures), evidence=evidence
            ).run()
        self.assertEqual(statuses(results)["memory-old-fact"], "pass")
        self.assertEqual([call[1] for call in evidence.fixture_calls], ["OLD000001", "OLD123456"])

    def test_memory_old_fact_rotates_summary_and_self_memory_consumed_fixtures(self):
        for field in ("rendered_summary_contains_marker", "marker_in_self_memory"):
            fixtures = (
                e2e_telegram.Fixture(query="старый вопрос", marker="OLD000001"),
                e2e_telegram.Fixture(query="что было в старом тесте?", marker="OLD123456"),
            )

            def fixture(chat_id, marker, field=field):
                if marker == "OLD000001":
                    return {**valid_fixture(), field: True}
                return valid_fixture()

            chat = self._old_fact_chat()
            evidence = FakeEvidence(fixture=fixture)
            with FakeServer(chat) as server:
                results = e2e_telegram.Runner(
                    self._old_fact_config(server.url, fixtures=fixtures), evidence=evidence
                ).run()
            self.assertEqual(statuses(results)["memory-old-fact"], "pass")
            self.assertEqual(statuses(results)["memory-recall-execution"], "pass")
            self.assertEqual(
                [call[1] for call in evidence.fixture_calls], ["OLD000001", "OLD123456"]
            )

    def test_memory_recall_execution_can_pass_when_answer_fails(self):
        chat = self._old_fact_chat(reply_text="НЕЗНАЮ")
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._old_fact_config(server.url), evidence=FakeEvidence()
            ).run()
        self.assertEqual(statuses(results)["memory-old-fact"], "fail")
        self.assertEqual(statuses(results)["memory-recall-execution"], "pass")

    def test_memory_recall_execution_fails_closed_on_trace_gaps(self):
        cases = (
            (make_turn_logs(outcome="error"), "outcome ok"),
            (make_turn_logs(tools=("chat_search",)), "chat_search"),
            (make_turn_logs(recall='proactive recall finished reason="empty" candidates=5 selected=0 chars=0 elapsed_ms=1'), "hit"),
            (make_turn_logs(recall="proactive recall degraded reason=qdrant candidates=0 selected=0 chars=0 elapsed_ms=1"), "hit"),
            ("", "empty"),
        )
        for logs, needle in cases:
            chat = self._old_fact_chat()
            with FakeServer(chat) as server:
                results = e2e_telegram.Runner(
                    self._old_fact_config(server.url), evidence=FakeEvidence(logs=logs)
                ).run()
            self.assertEqual(statuses(results)["memory-old-fact"], "pass")
            execution = results[-1]
            self.assertEqual(execution.status, "fail")
            self.assertIn(needle, execution.detail)

    def test_memory_recall_execution_fails_on_probe_gaps_and_unavailable_logs(self):
        chat = self._old_fact_chat()
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._old_fact_config(server.url),
                evidence=FakeEvidence(probe={"matches": []}),
            ).run()
        self.assertEqual(statuses(results)["memory-recall-execution"], "fail")
        self.assertIn("not found", results[-1].detail)

        chat = self._old_fact_chat()
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._old_fact_config(server.url),
                evidence=FakeEvidence(probe={"matches": [valid_probe()["matches"][0], valid_probe()["matches"][0]]}),
            ).run()
        self.assertEqual(statuses(results)["memory-recall-execution"], "fail")
        self.assertIn("ambiguous", results[-1].detail)

        chat = self._old_fact_chat()
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._old_fact_config(server.url),
                evidence=FakeEvidence(logs_error=e2e_telegram.EvidenceFailed("log capture exceeded byte cap")),
            ).run()
        self.assertEqual(statuses(results)["memory-recall-execution"], "fail")
        self.assertIn("byte cap", results[-1].detail)

        chat = self._old_fact_chat()
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                self._old_fact_config(server.url),
                evidence=FakeEvidence(logs_error=e2e_telegram.EvidenceUnavailable("docker unavailable")),
            ).run()
        self.assertEqual(statuses(results)["memory-recall-execution"], "skip")
        self.assertIn("inconclusive", results[-1].detail)

    def test_memory_old_fact_preflight_requires_debug_or_trace(self):
        for level in ("info", "warn", "off"):
            chat = self._old_fact_chat()
            evidence = FakeEvidence(log_level={"level": level})
            with FakeServer(chat) as server:
                results = e2e_telegram.Runner(
                    self._old_fact_config(server.url), evidence=evidence
                ).run()
            self.assertEqual(statuses(results)["memory-old-fact"], "skip")
            self.assertEqual(statuses(results)["memory-recall-execution"], "skip")
            self.assertIn("log.level=debug", results[-2].detail)
            sent = [
                args
                for name, args in chat.calls
                if name == "send_message" and "PRB" in args["message"]
            ]
            self.assertEqual(sent, [])
            self.assertEqual(evidence.fixture_calls, [])

    def test_memory_old_fact_handles_mcp_errors_during_correlation(self):
        chat = self._old_fact_chat()
        with FakeServer(chat) as server:
            runner = e2e_telegram.Runner(
                self._old_fact_config(server.url), evidence=FakeEvidence()
            )
            original = runner._latest_id
            calls = {"count": 0}

            def flaky_latest():
                calls["count"] += 1
                if calls["count"] == 1:
                    return original()
                raise e2e_telegram.Unavailable("mcp down")

            runner._latest_id = flaky_latest
            results = runner.run()
        self.assertEqual(statuses(results)["memory-old-fact"], "fail")
        self.assertEqual(statuses(results)["memory-recall-execution"], "fail")
        self.assertIn("mcp down", results[-2].detail)

        chat = self._old_fact_chat()
        with FakeServer(chat) as server:
            runner = e2e_telegram.Runner(
                self._old_fact_config(server.url), evidence=FakeEvidence()
            )
            runner._sent_probe_id = lambda *args: (_ for _ in ()).throw(
                e2e_telegram.Failed("list failed")
            )
            results = runner.run()
        self.assertEqual(statuses(results)["memory-old-fact"], "fail")
        self.assertEqual(statuses(results)["memory-recall-execution"], "fail")
        self.assertIn("list failed", results[-2].detail)

    def test_memory_old_fact_skips_without_evidence_container(self):
        chat = self._old_fact_chat()
        cfg = config(
            "http://127.0.0.1:1/mcp",
            memory_old_fact_fixtures=(
                e2e_telegram.Fixture(query="что было в старом тесте?", marker="OLD123456"),
            ),
        )
        results = e2e_telegram.Runner(cfg).run()
        self.assertEqual(statuses(results), {"mcp": "skip"})
        with FakeServer(chat) as server:
            results = e2e_telegram.Runner(
                config(
                    server.url,
                    memory_old_fact_fixtures=(
                        e2e_telegram.Fixture(query="что было в старом тесте?", marker="OLD123456"),
                    ),
                ),
                evidence=FakeEvidence(),
            ).run()
        self.assertEqual(statuses(results)["memory-old-fact"], "skip")
        self.assertEqual(statuses(results)["memory-recall-execution"], "skip")
        sent = [
            args
            for name, args in chat.calls
            if name == "send_message" and "что было в старом тесте?" in args["message"]
        ]
        self.assertEqual(sent, [])


class CliTests(unittest.TestCase):
    def test_absent_config_skips(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            with mock.patch.dict(os.environ, {e2e_telegram.CONFIG_ENV: str(path)}, clear=False):
                self.assertEqual(e2e_telegram.main([]), 0)

    def test_absent_config_fails_when_required(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            with mock.patch.dict(os.environ, {e2e_telegram.CONFIG_ENV: str(path)}, clear=False):
                self.assertEqual(e2e_telegram.main(["--require"]), 1)

    def test_invalid_config_exits_two(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text("{not json", encoding="utf-8")
            with mock.patch.dict(os.environ, {e2e_telegram.CONFIG_ENV: str(path)}, clear=False):
                self.assertEqual(e2e_telegram.main([]), 2)

    def test_failing_check_exits_one(self):
        chat = FakeChat(tools=["send_message"])
        with FakeServer(chat) as server, tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(
                json.dumps({"chat_id": -100123, "bot_username": "maksut_bot", "mcp_url": server.url}),
                encoding="utf-8",
            )
            with mock.patch.dict(os.environ, {e2e_telegram.CONFIG_ENV: str(path)}, clear=False):
                self.assertEqual(e2e_telegram.main([]), 1)

    def test_require_turns_skip_into_failure(self):
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        with tempfile.TemporaryDirectory() as tmp:
            path = pathlib.Path(tmp) / "e2e.json"
            path.write_text(
                json.dumps(
                    {
                        "chat_id": -100123,
                        "bot_username": "maksut_bot",
                        "mcp_url": f"http://127.0.0.1:{port}/mcp",
                        "require": True,
                    }
                ),
                encoding="utf-8",
            )
            with mock.patch.dict(os.environ, {e2e_telegram.CONFIG_ENV: str(path)}, clear=False):
                self.assertEqual(e2e_telegram.main([]), 1)


def live_config() -> e2e_telegram.Config | None:
    try:
        return e2e_telegram.load_config()
    except e2e_telegram.ConfigError:
        return None


LIVE = live_config()


@unittest.skipUnless(LIVE is not None, "no self-improve/e2e.json: the Telegram MCP is unavailable here")
class LiveTelegramTests(unittest.TestCase):
    def test_feature_works_on_the_real_chat(self):
        results = e2e_telegram.Runner(LIVE).run()
        failures = [f"{result.name}: {result.detail}" for result in results if result.status == "fail"]
        print(e2e_telegram.render(results), file=sys.stderr)
        self.assertEqual(failures, [])


if __name__ == "__main__":
    unittest.main()
