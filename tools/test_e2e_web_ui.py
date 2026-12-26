"""Tests for the web panel E2E runner in `tools/e2e_web_ui.py`."""
from __future__ import annotations

import contextlib
import io
import json
import os
import re
import struct
import tempfile
import unittest
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from unittest import mock

try:
    from tools import e2e_web_ui
except ModuleNotFoundError:
    import e2e_web_ui

ROOT = Path(__file__).resolve().parent.parent


def read_rust_csp() -> str:
    source = (ROOT / "src" / "web_static.rs").read_text(encoding="utf-8")
    match = re.search(r'const CSP: &str = "(.*?)";', source, re.DOTALL)
    if match is None:
        raise AssertionError("CSP constant not found in src/web_static.rs")
    return re.sub(r"\\\s*\n\s*", "", match.group(1))


class ServerTestCase(unittest.TestCase):
    def setUp(self):
        self.server = e2e_web_ui.MockServer()
        self.server.start()
        self.addCleanup(self.server.close)

    def call(self, method: str, path: str, payload=None, cookie: str | None = None):
        data = None if payload is None else json.dumps(payload).encode("utf-8")
        url = self.server.base_url.rstrip("/") + path
        request = urllib.request.Request(url, data=data, method=method)
        if payload is not None:
            request.add_header("Content-Type", "application/json")
        if cookie:
            request.add_header("Cookie", cookie)
        try:
            with urllib.request.urlopen(request, timeout=5) as response:
                return response.status, response.headers, response.read()
        except urllib.error.HTTPError as error:
            with error:
                return error.code, error.headers, error.read()

    def json_body(self, response):
        return json.loads(response[2].decode("utf-8"))

    def login_cookie(self, password: str | None = None) -> str:
        password = e2e_web_ui.TEST_PASSWORD if password is None else password
        status, headers, _ = self.call(
            "POST", "/api/auth/login", {"password": password}
        )
        self.assertEqual(status, 200)
        header = headers.get("Set-Cookie", "")
        self.assertIn(f"{e2e_web_ui.SESSION_COOKIE}=", header)
        token = header.split(";", 1)[0].split("=", 1)[1]
        return f"{e2e_web_ui.SESSION_COOKIE}={token}"


class AssetTests(ServerTestCase):
    def test_csp_matches_rust_source(self):
        self.assertEqual(e2e_web_ui.CSP, read_rust_csp())

    def test_all_asset_routes_served_with_csp(self):
        expected = {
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
        self.assertEqual(set(e2e_web_ui.ASSET_ROUTES), set(expected))
        files = {path.name for path in e2e_web_ui.WEB_ASSETS.iterdir() if path.is_file()}
        self.assertEqual({filename for filename, _ in expected.values()}, files)
        csp = read_rust_csp()
        for path, (filename, content_type) in expected.items():
            status, headers, body = self.call("GET", path)
            self.assertEqual(status, 200, path)
            self.assertEqual(body, (e2e_web_ui.WEB_ASSETS / filename).read_bytes())
            self.assertEqual(headers.get("Content-Type"), content_type)
            self.assertEqual(headers.get("Content-Security-Policy"), csp)
            self.assertEqual(headers.get("X-Content-Type-Options"), "nosniff")
            self.assertEqual(headers.get("Referrer-Policy"), "no-referrer")
            self.assertEqual(headers.get("Cache-Control"), "no-store")
        status, _, body = self.call("GET", "/favicon.ico")
        self.assertEqual(status, 204)
        self.assertEqual(body, b"")


class AuthTests(ServerTestCase):
    def test_unauthenticated_api_returns_401(self):
        cases = [
            ("GET", "/api/memory", None),
            ("POST", "/api/memory", {"topic": "t", "fact": "f"}),
            ("PUT", "/api/memory/t", {"fact": "f"}),
            ("DELETE", "/api/memory/t", None),
            ("GET", "/api/config", None),
            ("PUT", "/api/config", {"key": "log.level", "value": "warn"}),
            ("GET", "/api/chats", None),
            ("PUT", "/api/chats/1001", {"enabled": True}),
            ("DELETE", "/api/chats/1001", None),
            ("GET", "/api/chats/1001/memory", None),
            ("POST", "/api/chats/1001/forget", {"id": 101}),
            ("GET", "/api/chats/1001/media/102", None),
            ("GET", "/api/usage/summary", None),
            ("GET", "/api/scheduled-tasks", None),
            ("POST", "/api/scheduled-tasks", {}),
            ("PUT", "/api/scheduled-tasks/7", {"prompt": "x"}),
            ("DELETE", "/api/scheduled-tasks/7", None),
            ("POST", "/api/scheduled-tasks/7/run", {}),
            ("GET", "/api/scheduled-tasks/7/runs", None),
            ("POST", "/api/auth/password", {"current": "x", "new": "y"}),
        ]
        for method, path, payload in cases:
            status, _, body = self.call(method, path, payload)
            self.assertEqual(status, 401, f"{method} {path}")
            self.assertEqual(self.json_body((status, {}, body)), {"error": "нужна авторизация"})
        status, _, body = self.call("GET", "/api/auth")
        self.assertEqual(status, 200)
        self.assertEqual(self.json_body((status, {}, body)), {"state": "login"})

    def test_login_flow_and_logout(self):
        status, _, body = self.call("POST", "/api/auth/login", {"password": "wrong"})
        self.assertEqual(status, 401)
        self.assertEqual(self.json_body((status, {}, body)), {"error": "Неверный пароль"})

        status, headers, body = self.call(
            "POST", "/api/auth/login", {"password": e2e_web_ui.TEST_PASSWORD}
        )
        self.assertEqual(status, 200)
        self.assertEqual(self.json_body((status, {}, body)), {"ok": True})
        cookie_header = headers.get("Set-Cookie", "")
        self.assertIn("HttpOnly", cookie_header)
        self.assertIn("SameSite=Strict", cookie_header)
        self.assertIn("Path=/", cookie_header)
        cookie = self.login_cookie()

        status, _, body = self.call("GET", "/api/auth", cookie=cookie)
        self.assertEqual(self.json_body((status, {}, body)), {"state": "ok"})
        status, _, body = self.call("GET", "/api/usage/summary", cookie=cookie)
        self.assertEqual(status, 200)
        self.assertEqual(self.json_body((status, {}, body)), self.server.usage)
        status, _, body = self.call("GET", "/api/memory", cookie=cookie)
        self.assertEqual(status, 200)
        memory = self.json_body((status, {}, body))
        self.assertIsInstance(memory, list)
        self.assertIn("topic", memory[0])
        self.assertIn("topic_max_chars", memory[0])

        status, headers, _ = self.call("POST", "/api/auth/logout", cookie=cookie)
        self.assertEqual(status, 204)
        self.assertIn("Max-Age=0", headers.get("Set-Cookie", ""))
        status, _, body = self.call("GET", "/api/auth", cookie=cookie)
        self.assertEqual(self.json_body((status, {}, body)), {"state": "login"})
        status, _, _ = self.call("GET", "/api/memory", cookie=cookie)
        self.assertEqual(status, 401)

    def test_setup_and_password_change(self):
        self.server.configured = False
        self.server.password = ""
        status, _, body = self.call("GET", "/api/auth")
        self.assertEqual(self.json_body((status, {}, body)), {"state": "setup"})
        status, _, _ = self.call("POST", "/api/auth/setup", {"password": "short"})
        self.assertEqual(status, 422)
        status, _, body = self.call(
            "POST", "/api/auth/setup", {"password": "setup-password-ok"}
        )
        self.assertEqual(status, 200)
        self.assertEqual(self.json_body((status, {}, body)), {"ok": True})
        cookie = self.login_cookie("setup-password-ok")
        status, _, body = self.call("GET", "/api/auth", cookie=cookie)
        self.assertEqual(self.json_body((status, {}, body)), {"state": "ok"})
        status, _, _ = self.call(
            "POST", "/api/auth/setup", {"password": "another-password"}
        )
        self.assertEqual(status, 409)

        status, _, _ = self.call(
            "POST",
            "/api/auth/password",
            {"current": "wrong", "new": "new-password-ok"},
            cookie=cookie,
        )
        self.assertEqual(status, 401)
        status, _, _ = self.call(
            "POST",
            "/api/auth/password",
            {"current": "setup-password-ok", "new": "short"},
            cookie=cookie,
        )
        self.assertEqual(status, 422)
        status, _, body = self.call(
            "POST",
            "/api/auth/password",
            {"current": "setup-password-ok", "new": "new-password-ok"},
            cookie=cookie,
        )
        self.assertEqual(status, 200)
        self.assertEqual(self.json_body((status, {}, body)), {"ok": True})
        status, _, _ = self.call(
            "POST", "/api/auth/login", {"password": "setup-password-ok"}
        )
        self.assertEqual(status, 401)
        status, _, _ = self.call(
            "POST", "/api/auth/login", {"password": "new-password-ok"}
        )
        self.assertEqual(status, 200)


class MockRouteTests(ServerTestCase):
    def setUp(self):
        super().setUp()
        self.cookie = self.login_cookie()

    def test_memory_crud(self):
        status, _, body = self.call("GET", "/api/memory", cookie=self.cookie)
        self.assertEqual(status, 200)
        self.assertEqual(len(self.json_body((status, {}, body))), 2)
        status, _, body = self.call(
            "POST",
            "/api/memory",
            {"topic": "тест", "fact": "Новый факт", "source_url": ""},
            cookie=self.cookie,
        )
        self.assertEqual(status, 200)
        created = self.json_body((status, {}, body))
        self.assertEqual(created["topic"], "тест")
        self.assertEqual(created["fact"], "Новый факт")

        encoded = urllib.parse.quote("тест", safe="")
        status, _, body = self.call(
            "PUT",
            f"/api/memory/{encoded}",
            {"fact": "Обновлённый факт", "source_url": "https://example.com/x", "new_topic": "тема"},
            cookie=self.cookie,
        )
        self.assertEqual(status, 200)
        updated = self.json_body((status, {}, body))
        self.assertEqual(updated["topic"], "тема")
        self.assertEqual(updated["fact"], "Обновлённый факт")
        self.assertEqual(updated["source_url"], "https://example.com/x")

        status, _, body = self.call(
            "DELETE", f"/api/memory/{urllib.parse.quote('тема', safe='')}", cookie=self.cookie
        )
        self.assertEqual(status, 200)
        self.assertEqual(self.json_body((status, {}, body)), {"deleted": True, "topic": "тема"})
        status, _, _ = self.call(
            "DELETE", f"/api/memory/{urllib.parse.quote('тема', safe='')}", cookie=self.cookie
        )
        self.assertEqual(status, 404)

    def test_config_routes(self):
        status, _, body = self.call("GET", "/api/config", cookie=self.cookie)
        self.assertEqual(status, 200)
        sections = self.json_body((status, {}, body))
        self.assertIsInstance(sections, list)
        self.assertIn("keys", sections[0])
        status, _, body = self.call(
            "PUT",
            "/api/config",
            {"key": "log.level", "value": "warn"},
            cookie=self.cookie,
        )
        self.assertEqual(status, 200)
        reply = self.json_body((status, {}, body))
        self.assertEqual(reply["value"], "warn")
        self.assertTrue(reply["restart_required"])
        status, _, body = self.call(
            "PUT", "/api/config", {"key": "log.level", "reset": True}, cookie=self.cookie
        )
        self.assertEqual(status, 200)
        self.assertEqual(self.json_body((status, {}, body))["value"], "info")
        status, _, _ = self.call(
            "PUT", "/api/config", {"key": "missing.key", "value": "x"}, cookie=self.cookie
        )
        self.assertEqual(status, 400)

    def test_chat_routes_and_media(self):
        status, _, body = self.call("GET", "/api/chats", cookie=self.cookie)
        self.assertEqual(status, 200)
        listing = self.json_body((status, {}, body))
        self.assertEqual(listing["defaults"], {"router_mode": "off", "router_min_confidence": 0.6})
        self.assertEqual([chat["chat_id"] for chat in listing["chats"]], [1001, 1002])
        self.assertNotIn("summary_chars", listing["chats"][0])
        self.assertNotIn("summary_updated_at", listing["chats"][0])

        status, _, body = self.call(
            "PUT",
            "/api/chats/1001",
            {"router_mode": "jev", "router_min_confidence": 0.8, "enabled": True},
            cookie=self.cookie,
        )
        self.assertEqual(status, 200)
        updated = self.json_body((status, {}, body))
        self.assertEqual(updated["router_mode"], "jev")
        self.assertEqual(updated["router_min_confidence"], 0.8)
        self.assertTrue(updated["enabled"])
        status, _, body = self.call("DELETE", "/api/chats/1001", cookie=self.cookie)
        self.assertEqual(status, 200)
        self.assertTrue(self.json_body((status, {}, body))["deleted"])

        status, _, body = self.call("GET", "/api/chats/1001/memory", cookie=self.cookie)
        self.assertEqual(status, 200)
        memory = self.json_body((status, {}, body))
        self.assertNotIn("summary", memory)
        self.assertEqual(memory["messages"][0]["author_name"], "Владелец")
        self.assertFalse(memory["has_more"])

        status, _, body = self.call(
            "GET", "/api/chats/1001/memory?before_id=103&limit=1", cookie=self.cookie
        )
        self.assertEqual(status, 200)
        paged = self.json_body((status, {}, body))
        self.assertNotIn("summary", paged)
        self.assertEqual(len(paged["messages"]), 1)
        self.assertTrue(paged["has_more"])
        status, _, _ = self.call(
            "GET", "/api/chats/1001/memory?before_id=0", cookie=self.cookie
        )
        self.assertEqual(status, 400)

        for method in ("PUT", "DELETE"):
            status, _, _ = self.call(
                method, "/api/chats/1001/memory", {"summary": "Новая сводка"}, cookie=self.cookie
            )
            self.assertEqual(status, 404)

        status, _, body = self.call(
            "POST", "/api/chats/1001/forget", {"id": 101}, cookie=self.cookie
        )
        self.assertEqual(status, 200)
        self.assertEqual(
            self.json_body((status, {}, body)),
            {"chat_id": 1001, "id": 101, "forgotten": True},
        )
        status, _, body = self.call(
            "POST", "/api/chats/1002/forget", {"id": 202}, cookie=self.cookie
        )
        self.assertEqual(status, 200)
        self.assertEqual(
            self.json_body((status, {}, body)),
            {"chat_id": 1002, "id": 202, "forgotten": True},
        )

        status, headers, body = self.call(
            "GET", "/api/chats/1001/media/102", cookie=self.cookie
        )
        self.assertEqual(status, 200)
        self.assertEqual(headers.get("Content-Type"), "image/png")
        self.assertTrue(body.startswith(b"\x89PNG\r\n\x1a\n"))
        width, height = struct.unpack("!II", body[16:24])
        self.assertEqual((width, height), (1, 1))
        status, _, _ = self.call("GET", "/api/chats/1001/media/999", cookie=self.cookie)
        self.assertEqual(status, 404)

    def test_task_routes(self):
        status, _, body = self.call("GET", "/api/scheduled-tasks", cookie=self.cookie)
        self.assertEqual(status, 200)
        listing = self.json_body((status, {}, body))
        self.assertIn("defaults", listing)
        self.assertEqual([task["id"] for task in listing["tasks"]], [7])

        status, _, body = self.call(
            "POST",
            "/api/scheduled-tasks",
            {
                "chat_id": 1001,
                "prompt": "Новая задача",
                "cron_expr": "0 9 * * *",
                "enabled": True,
                "spend_cap_usd": 0.25,
            },
            cookie=self.cookie,
        )
        self.assertEqual(status, 201)
        created = self.json_body((status, {}, body))
        task_id = created["id"]
        self.assertEqual(created["prompt"], "Новая задача")

        status, _, body = self.call(
            "PUT",
            f"/api/scheduled-tasks/{task_id}",
            {"prompt": "Изменённая задача", "enabled": False},
            cookie=self.cookie,
        )
        self.assertEqual(status, 200)
        updated = self.json_body((status, {}, body))
        self.assertEqual(updated["prompt"], "Изменённая задача")
        self.assertFalse(updated["enabled"])

        status, _, body = self.call(
            "POST", f"/api/scheduled-tasks/{task_id}/run", {}, cookie=self.cookie
        )
        self.assertEqual(status, 202)
        run_id = self.json_body((status, {}, body))["run_id"]
        status, _, body = self.call(
            "GET", f"/api/scheduled-tasks/{task_id}/runs", cookie=self.cookie
        )
        self.assertEqual(status, 200)
        runs = self.json_body((status, {}, body))["runs"]
        self.assertEqual(runs[0]["id"], run_id)
        self.assertEqual(runs[0]["trigger"], "manual")

        status, _, body = self.call(
            "DELETE", f"/api/scheduled-tasks/{task_id}", cookie=self.cookie
        )
        self.assertEqual(status, 200)
        self.assertTrue(self.json_body((status, {}, body))["deleted"])
        status, _, _ = self.call(
            "GET", f"/api/scheduled-tasks/{task_id}/runs", cookie=self.cookie
        )
        self.assertEqual(status, 404)


class WebSocketFrameTests(unittest.TestCase):
    def test_short_frames_round_trip(self):
        for payload in (b"", b"hi", b"x" * 125):
            for mask in (True, False):
                encoded = e2e_web_ui.encode_frame(
                    payload,
                    e2e_web_ui.OP_BINARY,
                    mask=mask,
                    mask_key=b"\x01\x02\x03\x04",
                )
                self.assertEqual(encoded[1] & 0x7F, len(payload))
                self.assertEqual(bool(encoded[1] & 0x80), mask)
                frame = e2e_web_ui.decode_frame(encoded)
                self.assertTrue(frame.fin)
                self.assertEqual(frame.opcode, e2e_web_ui.OP_BINARY)
                self.assertEqual(frame.payload, payload)
                self.assertEqual(frame.end, len(encoded))

    def test_extended_126_frames_round_trip(self):
        for size in (126, 130, 700):
            payload = bytes(index % 256 for index in range(size))
            for mask in (True, False):
                encoded = e2e_web_ui.encode_frame(
                    payload,
                    e2e_web_ui.OP_BINARY,
                    mask=mask,
                    mask_key=b"\xaa\xbb\xcc\xdd",
                )
                self.assertEqual(encoded[1] & 0x7F, 126)
                frame = e2e_web_ui.decode_frame(encoded)
                self.assertEqual(frame.opcode, e2e_web_ui.OP_BINARY)
                self.assertEqual(frame.payload, payload)
                self.assertEqual(frame.end, len(encoded))

    def test_decode_offset_and_truncation(self):
        first = e2e_web_ui.encode_frame(b"one", mask_key=b"\x01\x02\x03\x04")
        second = e2e_web_ui.encode_frame(b"two", mask_key=b"\x05\x06\x07\x08")
        combined = first + second
        decoded_first = e2e_web_ui.decode_frame(combined)
        self.assertEqual(decoded_first.payload, b"one")
        decoded_second = e2e_web_ui.decode_frame(combined, decoded_first.end)
        self.assertEqual(decoded_second.payload, b"two")
        self.assertEqual(decoded_second.end, len(combined))
        with self.assertRaises(e2e_web_ui.IncompleteFrame):
            e2e_web_ui.decode_frame(first[:-1])
        with self.assertRaises(e2e_web_ui.IncompleteFrame):
            e2e_web_ui.decode_frame(b"")


class CliTests(unittest.TestCase):
    def run_cli(self, args, env_overrides=None):
        env = {
            key: value
            for key, value in os.environ.items()
            if key not in (e2e_web_ui.CHROME_ENV, e2e_web_ui.REQUIRE_ENV)
        }
        env.update(env_overrides or {})
        stdout = io.StringIO()
        stderr = io.StringIO()
        with mock.patch.dict(os.environ, env, clear=True):
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                code = e2e_web_ui.main(args)
        return code, stdout.getvalue(), stderr.getvalue()

    def test_missing_chromium_skips(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = os.path.join(tmp, "no-chromium")
            code, out, _ = self.run_cli(["--chrome", missing])
        self.assertEqual(code, 0)
        self.assertIn("SKIP", out)

    def test_require_flag_turns_skip_into_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = os.path.join(tmp, "no-chromium")
            code, out, _ = self.run_cli(["--chrome", missing, "--require"])
        self.assertEqual(code, 1)
        self.assertIn("SKIP", out)

    def test_require_env_turns_skip_into_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = os.path.join(tmp, "no-chromium")
            code, out, _ = self.run_cli(
                ["--chrome", missing], {e2e_web_ui.REQUIRE_ENV: "1"}
            )
        self.assertEqual(code, 1)
        self.assertIn("SKIP", out)

    def test_chrome_env_override(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = os.path.join(tmp, "no-chromium")
            code, out, _ = self.run_cli([], {e2e_web_ui.CHROME_ENV: missing})
        self.assertEqual(code, 0)
        self.assertIn("SKIP", out)

    def test_candidate_search_order(self):
        searched = []

        def which(name):
            searched.append(name)
            if name == "chromium-browser":
                return "/opt/fake/chromium-browser"
            return None

        with mock.patch.object(e2e_web_ui.shutil, "which", side_effect=which):
            found = e2e_web_ui.locate_chromium(environ={})
        self.assertEqual(found, "/opt/fake/chromium-browser")
        self.assertEqual(searched, ["chromium", "chromium-browser"])


if __name__ == "__main__":
    unittest.main()
