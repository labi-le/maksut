import importlib.util
import json
import os
import pathlib
import subprocess
import tempfile
import time
import unittest
from unittest import mock


def load(tmp):
    os.environ["SELF_IMPROVE_DIR"] = str(pathlib.Path(tmp) / "queue")
    os.environ["SELF_IMPROVE_REPO"] = str(pathlib.Path(tmp) / "repo")
    os.environ["OWNER_ID"] = "42"
    for name in (
        "queue/inbox",
        "queue/outbox",
        "queue/approvals",
        "queue/rejections",
        "queue/tmp",
    ):
        (pathlib.Path(tmp) / name).mkdir(parents=True, exist_ok=True)
    spec = importlib.util.spec_from_file_location(
        "orch", pathlib.Path(__file__).with_name("self_improve_orchestrator.py")
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class ApprovalTests(unittest.TestCase):
    def test_propose_writes_proposed_without_creating_issue(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            module.create_issue = lambda *args: self.fail(
                "create_issue must not run before owner approval"
            )
            module.propose(
                {
                    "id": "plan-1",
                    "goal": "добавь голосование",
                    "stage": "plan",
                    "chat_id": 10,
                    "source_chat_id": -100,
                    "proposed_by": 7,
                    "proposed_by_name": "bob",
                    "requested_by": 42,
                }
            )
            value = json.loads(
                (pathlib.Path(tmp) / "queue" / "outbox" / "plan-1.json").read_text()
            )
            self.assertEqual(value["status"], "proposed")
            self.assertEqual(value["goal"], "добавь голосование")
            self.assertEqual(value["issue_url"], "")
            self.assertEqual(value["proposed_by"], 7)
            self.assertEqual(value["proposed_by_name"], "bob")

    def test_approval_creates_github_issue_and_marks_issue_created(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            module.status(
                {
                    "id": "plan-2",
                    "chat_id": 10,
                    "goal": "сделай кнопку",
                    "proposed_by": 7,
                    "proposed_by_name": "bob",
                    "requested_by": 42,
                },
                "proposed",
                "сделай кнопку",
                stage="plan",
            )
            (pathlib.Path(tmp) / "queue" / "approvals" / "plan-2.json").write_text(
                json.dumps({"id": "plan-2", "requested_by": 42})
            )
            module.create_issue = (
                lambda value: "https://github.com/labi-le/maksut/issues/15"
            )
            module.process_approvals()
            value = json.loads(
                (pathlib.Path(tmp) / "queue" / "outbox" / "plan-2.json").read_text()
            )
            self.assertEqual(value["status"], "issue_created")
            self.assertEqual(
                value["issue_url"], "https://github.com/labi-le/maksut/issues/15"
            )
            self.assertFalse(
                (pathlib.Path(tmp) / "queue" / "approvals" / "plan-2.json").exists()
            )

    def test_approval_marks_failed_when_issue_creation_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            module.status(
                {"id": "plan-fail", "chat_id": 10, "goal": "x", "requested_by": 42},
                "proposed",
                "x",
            )
            (pathlib.Path(tmp) / "queue" / "approvals" / "plan-fail.json").write_text(
                json.dumps({"id": "plan-fail", "requested_by": 42})
            )
            module.create_issue = lambda value: ""
            module.process_approvals()
            value = json.loads(
                (pathlib.Path(tmp) / "queue" / "outbox" / "plan-fail.json").read_text()
            )
            self.assertEqual(value["status"], "failed")


    def test_approval_marks_failed_when_gh_times_out(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            module.status(
                {"id": "plan-timeout", "chat_id": 10, "goal": "x", "requested_by": 42},
                "proposed",
                "x",
            )
            (pathlib.Path(tmp) / "queue" / "approvals" / "plan-timeout.json").write_text(
                json.dumps({"id": "plan-timeout", "requested_by": 42})
            )

            def timeout_run(*args, **kwargs):
                raise module.subprocess.TimeoutExpired(cmd=["gh"], timeout=60)

            module.run = timeout_run
            module.process_approvals()
            value = json.loads(
                (pathlib.Path(tmp) / "queue" / "outbox" / "plan-timeout.json").read_text()
            )
            self.assertEqual(value["status"], "failed")
    def test_rejection_is_terminal_without_creating_issue(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            module.status(
                {
                    "id": "plan-3",
                    "chat_id": 10,
                    "goal": "план",
                    "requested_by": 42,
                    "created_at": 1700000000,
                    "parent": "plan-0",
                },
                "proposed",
                "план",
            )
            (pathlib.Path(tmp) / "queue" / "rejections" / "plan-3.json").write_text(
                "reject"
            )
            module.create_issue = lambda *args: self.fail(
                "create_issue must not run on rejection"
            )
            module.process_approvals()
            value = json.loads(
                (pathlib.Path(tmp) / "queue" / "outbox" / "plan-3.json").read_text()
            )
            self.assertEqual(value["status"], "rejected")
            self.assertEqual(value["goal"], "план")
            self.assertEqual(value["chat_id"], 10)
            self.assertEqual(value["created_at"], 1700000000)
            self.assertEqual(value["requested_by"], 42)
            self.assertEqual(value["parent"], "plan-0")
            self.assertFalse(
                (pathlib.Path(tmp) / "queue" / "rejections" / "plan-3.json").exists()
            )

    def test_invalid_approval_marker_is_ignored_and_removed(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            module.status(
                {"id": "plan-5", "chat_id": 10, "goal": "x"}, "proposed", "x"
            )
            marker = pathlib.Path(tmp) / "queue" / "approvals" / "plan-5.json"
            marker.write_text(json.dumps({"id": "plan-5", "requested_by": 1}))
            module.create_issue = lambda *args: self.fail(
                "invalid marker must not create issue"
            )
            module.process_approvals()
            self.assertFalse(marker.exists())
            value = json.loads(
                (pathlib.Path(tmp) / "queue" / "outbox" / "plan-5.json").read_text()
            )
            self.assertEqual(value["status"], "proposed")

    def test_create_issue_returns_the_url_and_cleans_temp_file(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            previous_tz = os.environ.get("TZ")
            os.environ["TZ"] = "Europe/Moscow"
            time.tzset()

            def restore_tz():
                if previous_tz is None:
                    os.environ.pop("TZ", None)
                else:
                    os.environ["TZ"] = previous_tz
                time.tzset()

            self.addCleanup(restore_tz)
            calls = []
            captured_body = []

            def fake_run(args, **kwargs):
                calls.append(args)
                body_file = pathlib.Path(args[args.index("--body-file") + 1])
                captured_body.append(body_file.read_text())
                return type(
                    "P",
                    (),
                    {
                        "returncode": 0,
                        "stdout": "https://github.com/labi-le/maksut/issues/9\n",
                    },
                )()

            module.run = fake_run
            url = module.create_issue(
                {
                    "id": "propose-bob",
                    "goal": "добавь кнопку\nвторая строка",
                    "proposed_by": 7,
                    "proposed_by_name": "bob",
                    "username": "bob",
                    "created_at": 1700000000,
                    "feedback": "сделай синей",
                }
            )
            self.assertEqual(url, "https://github.com/labi-le/maksut/issues/9")
            self.assertIn("--body-file", calls[0])
            self.assertIn("добавь кнопку", captured_body[0])
            self.assertIn("предложение от @bob", captured_body[0])
            self.assertIn("время: 2023-11-15 01:13 MSK", captured_body[0])
            self.assertNotIn("Предложил:", captured_body[0])
            self.assertIn("Уточнение: сделай синей", captured_body[0])
            title = calls[0][calls[0].index("--title") + 1]
            self.assertEqual(title, "добавь кнопку вторая строка")
            self.assertNotIn("Maksut:", title)
            self.assertNotIn("\n", title)
            self.assertFalse(
                (pathlib.Path(tmp) / "queue" / "tmp" / "propose-bob-issue.md").exists()
            )

    def test_create_issue_uses_the_bot_display_stamp(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            captured_body = []

            def fake_run(args, **kwargs):
                body_file = pathlib.Path(args[args.index("--body-file") + 1])
                captured_body.append(body_file.read_text())
                return type(
                    "P",
                    (),
                    {
                        "returncode": 0,
                        "stdout": "https://github.com/labi-le/maksut/issues/9\n",
                    },
                )()

            module.run = fake_run
            module.create_issue(
                {
                    "id": "propose-bob",
                    "goal": "кнопка",
                    "proposed_by": 7,
                    "created_at": 1700000000,
                    "display_time": "2023-11-15 01:13 UTC+3",
                }
            )
            self.assertIn("время: 2023-11-15 01:13 UTC+3", captured_body[0])

    def test_missing_gh_auth_names_the_missing_token(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            module.run = lambda *args, **kwargs: type(
                "P",
                (),
                {
                    "returncode": 4,
                    "stdout": "",
                    "stderr": "To use GitHub CLI in automation, set the GH_TOKEN environment variable.",
                },
            )()
            with self.assertRaises(module.IssueError) as caught:
                module.create_issue({"id": "propose-bob", "goal": "добавь кнопку"})
            self.assertIn("GH_TOKEN", caught.exception.reason)

    def test_other_gh_failure_reports_the_exit_code(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            module.run = lambda *args, **kwargs: type(
                "P", (), {"returncode": 1, "stdout": "", "stderr": "HTTP 502"}
            )()
            with self.assertRaises(module.IssueError) as caught:
                module.create_issue({"id": "propose-bob", "goal": "добавь кнопку"})
            self.assertIn("1", caught.exception.reason)

    def test_gh_uses_the_repo_env_token_when_the_service_env_drifted(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            repo = pathlib.Path(tmp) / "repo"
            repo.mkdir(parents=True, exist_ok=True)
            (repo / ".env").write_text("BOT_TOKEN=x\nGITHUB_TOKEN=repo-env-token\n")
            captured = {}

            def fake_run(args, **kwargs):
                captured.update(kwargs.get("env") or {})
                return type(
                    "P",
                    (),
                    {
                        "returncode": 0,
                        "stdout": "https://github.com/labi-le/maksut/issues/9\n",
                        "stderr": "",
                    },
                )()

            module.run = fake_run
            with mock.patch.dict(
                module.os.environ, {"GH_TOKEN": "", "GITHUB_TOKEN": ""}, clear=False
            ):
                module.create_issue({"id": "propose-bob", "goal": "добавь кнопку"})
            self.assertEqual(captured.get("GH_TOKEN"), "repo-env-token")

    def test_approval_records_why_the_issue_was_not_created(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            module.status(
                {"id": "propose-bob", "chat_id": 10, "goal": "x", "requested_by": 42},
                "proposed",
                "x",
            )
            (pathlib.Path(tmp) / "queue" / "approvals" / "propose-bob.json").write_text(
                json.dumps({"id": "propose-bob", "requested_by": 42})
            )
            module.run = lambda *args, **kwargs: type(
                "P",
                (),
                {
                    "returncode": 4,
                    "stdout": "",
                    "stderr": "gh: To use GitHub CLI in automation, set the GH_TOKEN environment variable.",
                },
            )()
            module.process_approvals()
            value = json.loads(
                (pathlib.Path(tmp) / "queue" / "outbox" / "propose-bob.json").read_text()
            )
            self.assertEqual(value["status"], "failed")
            self.assertIn("GH_TOKEN", value["summary"])

    def test_approval_title_from_the_bot_wins_over_the_goal(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            module.status(
                {
                    "id": "propose-bob",
                    "chat_id": 10,
                    "goal": "сделай кнопку отмены в меню заявок",
                    "proposed_by": 7,
                    "username": "bob",
                    "requested_by": 42,
                    "created_at": 1700000000,
                },
                "proposed",
                "ok",
            )
            (pathlib.Path(tmp) / "queue" / "approvals" / "propose-bob.json").write_text(
                json.dumps(
                    {
                        "id": "propose-bob",
                        "requested_by": 42,
                        "title": "кнопка отмены",
                    }
                )
            )
            captured = []
            module.create_issue = lambda value: captured.append(dict(value)) or ""
            module.process_approvals()
            self.assertEqual(len(captured), 1)
            self.assertEqual(captured[0]["title"], "кнопка отмены")
            self.assertEqual(captured[0]["username"], "bob")

    def test_issue_title_falls_back_to_a_short_goal(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            title = module.issue_title(
                {"goal": "  первые   слова заявки " * 20}
            )
            self.assertLessEqual(len(title), 120)
            self.assertFalse(title.endswith(" "))
            self.assertTrue(title.startswith("первые слова заявки"))
            self.assertEqual(
                module.issue_title(
                    {
                        "goal": "Дать боту инструмент чтения собственных логов: новый owner-only tool read_logs в src/logging.rs"
                    }
                ),
                "Дать боту инструмент чтения собственных логов",
            )
            self.assertEqual(module.issue_title({"goal": "x", "title": " short "}), "short")

    def test_queue_sort_key_orders_priority_then_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            low = pathlib.Path(tmp) / "queue" / "outbox" / "low.json"
            high = pathlib.Path(tmp) / "queue" / "outbox" / "high.json"
            low.write_text(json.dumps({"priority": 0}))
            high.write_text(json.dumps({"priority": 5}))
            ordered = sorted([low, high], key=module.queue_sort_key)
            self.assertEqual([path.name for path in ordered], ["high.json", "low.json"])

    def test_status_preserves_priority_and_metadata(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            module.status(
                {
                    "id": "plan-1",
                    "priority": 7,
                    "created_at": 1700000000,
                    "requested_by": 42,
                    "parent": "plan-0",
                    "feedback": "сделай иначе",
                },
                "proposed",
                "ok",
            )
            stored = json.loads(
                (pathlib.Path(tmp) / "queue" / "outbox" / "plan-1.json").read_text()
            )
            self.assertEqual(stored["priority"], 7)
            self.assertEqual(stored["created_at"], 1700000000)
            self.assertGreaterEqual(stored["updated_at"], stored["created_at"])
            self.assertEqual(stored["requested_by"], 42)
            self.assertEqual(stored["parent"], "plan-0")
            self.assertEqual(stored["feedback"], "сделай иначе")


class SourceReloadTests(unittest.TestCase):
    def test_changed_source_requests_a_restart(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            script = pathlib.Path(tmp) / "orchestrator.py"
            script.write_text("POLL_SECONDS = 5\n")
            started = module.source_fingerprint(script)
            self.assertFalse(module.newer_source(started, script))
            script.write_text("POLL_SECONDS = 6\n")
            self.assertTrue(module.newer_source(started, script))

    def test_half_written_source_keeps_the_running_process(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            script = pathlib.Path(tmp) / "orchestrator.py"
            script.write_text("POLL_SECONDS = 5\n")
            started = module.source_fingerprint(script)
            script.write_text("def main(:\n")
            self.assertFalse(module.newer_source(started, script))

    def test_missing_source_keeps_the_running_process(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            started = module.source_fingerprint(pathlib.Path(tmp) / "gone.py")
            self.assertIsNone(started)
            self.assertFalse(module.newer_source(started, pathlib.Path(tmp) / "gone.py"))


class ChatAuditContractTests(unittest.TestCase):
    def audit_task(self, module, task_id="audit-0123456789abcdef-20261204"):
        return {
            "id": task_id,
            "requested_by": 42,
            "chat_id": 0,
            "source_chat_id": -1002045081420,
            "proposed_by": 42,
            "goal": "[p1] chat: empty replies\n\nбот молчит",
            "title": "chat: empty replies",
            "source": "chat_audit",
            "auto_issue": True,
            "severity": "p1",
            "fingerprint": "0123456789abcdef",
            "body": "## Что происходит\n\nбот молчит\n",
            "artifacts": ["message_id=227540"],
            "stage": "plan",
        }

    def test_valid_task_accepts_audit_fields(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            self.assertTrue(module.valid_task(self.audit_task(module)))

    def test_valid_task_rejects_bad_fingerprint_and_unanchored_auto(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            bad_fingerprint = self.audit_task(module)
            bad_fingerprint["fingerprint"] = "XYZ"
            self.assertFalse(module.valid_task(bad_fingerprint))
            unanchored = self.audit_task(module)
            unanchored["source"] = ""
            self.assertFalse(module.valid_task(unanchored))
            too_long = self.audit_task(module)
            too_long["body"] = "x" * 20001
            self.assertFalse(module.valid_task(too_long))

    def test_create_issue_uses_body_and_self_audit_label(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            captured = {}

            def fake_run(args, **kwargs):
                body_path = pathlib.Path(args[args.index("--body-file") + 1])
                captured["args"] = args
                captured["body"] = body_path.read_text()
                return subprocess.CompletedProcess(
                    args, 0, "https://github.com/labi-le/maksut/issues/9\n", ""
                )

            module.run = fake_run
            url = module.create_issue(self.audit_task(module))
            self.assertEqual(url, "https://github.com/labi-le/maksut/issues/9")
            self.assertIn("--label", captured["args"])
            self.assertIn("self-audit", captured["args"])
            self.assertIn("## Что происходит", captured["body"])
            self.assertIn(
                "self-audit-fingerprint: 0123456789abcdef", captured["body"]
            )
            self.assertNotIn("предложение от", captured["body"])

    def test_legacy_task_keeps_goal_body_without_label(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            captured = {}

            def fake_run(args, **kwargs):
                body_path = pathlib.Path(args[args.index("--body-file") + 1])
                captured["args"] = args
                captured["body"] = body_path.read_text()
                return subprocess.CompletedProcess(
                    args, 0, "https://github.com/labi-le/maksut/issues/10\n", ""
                )

            module.run = fake_run
            module.create_issue(
                {
                    "id": "propose-bob",
                    "requested_by": 42,
                    "chat_id": 10,
                    "goal": "сделай кнопку",
                    "created_at": 1_700_000_000,
                }
            )
            self.assertNotIn("--label", captured["args"])
            self.assertTrue(captured["body"].startswith("<!-- maksut-self-improve:"))

    def test_auto_issue_created_without_approval(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            task = self.audit_task(module)
            (pathlib.Path(tmp) / "queue" / "inbox" / f"{task['id']}.json").write_text(
                json.dumps(task)
            )
            module.duplicate_issue = lambda value: None
            module.create_issue = (
                lambda value: "https://github.com/labi-le/maksut/issues/11"
            )
            module.process_inbox({})
            value = json.loads(
                (pathlib.Path(tmp) / "queue" / "outbox" / f"{task['id']}.json").read_text()
            )
            self.assertEqual(value["status"], "issue_created")
            self.assertEqual(
                value["issue_url"], "https://github.com/labi-le/maksut/issues/11"
            )
            self.assertEqual(value["chat_id"], 0)
            self.assertEqual(value["fingerprint"], task["fingerprint"])

    def test_defensive_duplicate_rejects_without_create(self):
        with tempfile.TemporaryDirectory() as tmp:
            module = load(tmp)
            task = self.audit_task(module)
            (pathlib.Path(tmp) / "queue" / "inbox" / f"{task['id']}.json").write_text(
                json.dumps(task)
            )
            module.duplicate_issue = lambda value: 7
            module.create_issue = lambda value: self.fail(
                "duplicate fingerprint must not create a second issue"
            )
            module.process_inbox({})
            value = json.loads(
                (pathlib.Path(tmp) / "queue" / "outbox" / f"{task['id']}.json").read_text()
            )
            self.assertEqual(value["status"], "rejected")
            self.assertEqual(value["summary"], "дубликат #7")


if __name__ == "__main__":
    unittest.main()
