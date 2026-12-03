"""Tests for the independent pull-request reviewer in `tools/pr_review.py`."""

import io
import json
import os
import pathlib
import tempfile
import unittest
from email.message import Message
from contextlib import redirect_stderr, redirect_stdout
try:
    from tools import pr_review
except ModuleNotFoundError:
    import pr_review


def pull(**overrides):
    value = {
        "number": 31,
        "title": "chat: stop lowercasing replies at delivery",
        "body": "",
        "draft": False,
        "changed_files": 3,
        "additions": 12,
        "deletions": 30,
        "head": {"sha": "a" * 40},
        "base": {"ref": "main"},
        "user": {"login": "int8-ptr"},
    }
    value.update(overrides)
    return value


CLEAN = {"summary": "Изменение снимает приведение к нижнему регистру.", "verdict": "approve", "findings": []}


class FakeGitHub:
    def __init__(self, *, token="reviewer-token", login="maksut-reviewer", pull_value=None, diff="+hello\n-world\n",
                 reviews=None, fail_submit=False):
        self.token = token
        self.login = login
        self.pull_value = pull_value or pull()
        self.diff_value = diff
        self.reviews_value = [] if reviews is None else reviews
        self.fail_submit = fail_submit
        self.submitted = []

    def pull(self, number):
        return self.pull_value

    def diff(self, number, pull=None):
        return self.diff_value

    def reviews(self, number):
        return self.reviews_value

    def viewer_login(self):
        return self.login

    def submit_review(self, number, review):
        if self.fail_submit:
            raise pr_review.ReviewError("POST submit: HTTP 422")
        self.submitted.append(review)
        return {"id": 900 + len(self.submitted)}


class RecordingGitHub(pr_review.GitHub):
    def __init__(self, responses):
        super().__init__("reviewer-token", "labi-le/maksut")
        self.responses = list(responses)
        self.calls = []

    def _call(self, path, *, method="GET", payload=None, accept=pr_review.GITHUB_ACCEPT):
        self.calls.append((path, accept))
        value = self.responses.pop(0)
        if isinstance(value, Exception):
            raise value
        return value


def reviewer(github, answer=CLEAN, **kwargs):
    replies = answer if isinstance(answer, list) else [answer]
    replies = [json.dumps(item) if isinstance(item, dict) else item for item in replies]

    def complete(prompt):
        return replies.pop(0)

    return pr_review.Reviewer(
        github=github,
        complete=complete,
        repo="labi-le/maksut",
        number=31,
        model="gemini-4-argon",
        log=lambda message: None,
        **kwargs,
    )


class ParseTests(unittest.TestCase):
    def test_plain_and_fenced_json_are_accepted(self):
        payload = {"summary": "ok", "verdict": "approve", "findings": []}
        self.assertEqual(pr_review.parse_review(json.dumps(payload)), payload)
        fenced = "```json\n" + json.dumps(payload) + "\n```"
        self.assertEqual(pr_review.parse_review(fenced), payload)

    def test_findings_are_normalised(self):
        answer = json.dumps({
            "summary": "s",
            "verdict": "request_changes",
            "findings": [{"severity": "p1", "file": "src/chat.rs", "line": 12, "claim": "c", "evidence": "e"}],
        })
        review = pr_review.parse_review(answer)
        self.assertEqual(review["findings"][0]["severity"], "P1")
        self.assertEqual(review["findings"][0]["line"], 12)

    def test_invalid_severity_missing_claim_and_bad_verdict_are_rejected(self):
        for payload in (
            {"summary": "s", "verdict": "approve", "findings": [{"severity": "P9", "file": "a", "claim": "c"}]},
            {"summary": "s", "verdict": "approve", "findings": [{"severity": "P1", "file": "a", "claim": ""}]},
            {"summary": "s", "verdict": "lgtm", "findings": []},
            {"summary": "s", "verdict": "approve", "findings": "none"},
        ):
            with self.assertRaises(pr_review.ReviewError):
                pr_review.parse_review(json.dumps(payload))

    def test_answer_without_json_object_is_rejected(self):
        with self.assertRaises(pr_review.ReviewError):
            pr_review.parse_review("I think this looks fine")

    def test_non_integer_line_is_dropped(self):
        answer = json.dumps({
            "summary": "s",
            "verdict": "approve",
            "findings": [{"severity": "P3", "file": "a.rs", "line": "12", "claim": "c"}],
        })
        self.assertIsNone(pr_review.parse_review(answer)["findings"][0]["line"])


class DiffSplitTests(unittest.TestCase):
    def section(self, name, hunks):
        head = f"diff --git a/{name} b/{name}\n--- a/{name}\n+++ b/{name}\n"
        return head + "".join(f"@@ -{i},1 +{i},1 @@\n" + ("+line\n" * 40) for i in range(1, hunks + 1))

    def test_small_diff_stays_one_chunk(self):
        diff = self.section("a.rs", 1)
        self.assertEqual(pr_review.split_diff(diff), [diff])

    def test_every_chunk_repeats_the_file_header_and_respects_the_limit(self):
        diff = self.section("a.rs", 3) + self.section("b.rs", 3)
        chunks = pr_review.split_diff(diff, limit=700)
        self.assertGreater(len(chunks), 1)
        for chunk in chunks:
            self.assertLessEqual(len(chunk), 700)
            self.assertTrue(chunk.startswith(("diff --git a/a.rs ", "diff --git a/b.rs ")))
        self.assertEqual(sum(chunk.count("+line\n") for chunk in chunks), 6 * 40)

    def test_hunks_are_packed_up_to_the_limit(self):
        diff = self.section("a.rs", 4)
        header = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n"
        chunks = pr_review.split_diff(diff, limit=700)
        self.assertEqual(len(chunks), 2)
        self.assertTrue(all(chunk.startswith(header) for chunk in chunks))
        self.assertTrue(all(chunk.count("@@ ") == 2 for chunk in chunks))

    def test_single_huge_hunk_keeps_header_and_hunk_marker(self):
        header = "diff --git a/big.rs b/big.rs\n--- a/big.rs\n+++ b/big.rs\n"
        diff = header + "@@ -1,200 +1,200 @@\n" + "+0123456789\n" * 200
        chunks = pr_review.split_diff(diff, limit=700)
        self.assertGreater(len(chunks), 1)
        for chunk in chunks:
            self.assertLessEqual(len(chunk), 700)
            self.assertTrue(chunk.startswith(header))
            self.assertIn("@@ -1,200 +1,200 @@\n", chunk)
        self.assertEqual(sum(chunk.count("+0123456789\n") for chunk in chunks), 200)


class GitHubErrorTests(unittest.TestCase):
    def test_403_reports_the_permission_github_expects(self):
        headers = Message()
        headers["X-Accepted-GitHub-Permissions"] = "pull_requests=write"

        def failed(*args, **kwargs):
            return 403, '{"message":"Resource not accessible by personal access token"}', headers

        original = pr_review._request
        pr_review._request = failed
        try:
            with self.assertRaises(pr_review.ReviewError) as caught:
                pr_review.GitHub("token", "labi-le/maksut")._call("/pulls/31/reviews", method="POST", payload={})
        finally:
            pr_review._request = original
        self.assertIn("accepted: pull_requests=write", str(caught.exception))

    def test_too_large_pull_diff_falls_back_to_the_compare_endpoint(self):
        github = RecordingGitHub([
            pr_review.ReviewError("GET /pulls/31: HTTP 406: too_large"),
            "diff --git a/a.rs b/a.rs\n",
        ])
        value = {"base": {"sha": "b" * 40}, "head": {"sha": "a" * 40}}
        self.assertEqual(github.diff(31, value), "diff --git a/a.rs b/a.rs\n")
        self.assertEqual(github.calls[1][0], f"/compare/{'b' * 40}...{'a' * 40}")
        self.assertEqual(github.calls[1][1], "application/vnd.github.v3.diff")

    def test_diff_errors_other_than_too_large_propagate(self):
        github = RecordingGitHub([pr_review.ReviewError("GET /pulls/31: HTTP 404: not found")])
        with self.assertRaises(pr_review.ReviewError):
            github.diff(31)
        self.assertEqual(len(github.calls), 1)


class EventTests(unittest.TestCase):
    def review(self, *severities, verdict="approve"):
        return {
            "summary": "",
            "verdict": verdict,
            "findings": [
                {"severity": severity, "file": "a.rs", "line": 1, "claim": "c", "evidence": ""}
                for severity in severities
            ],
        }

    def test_blocking_findings_request_changes(self):
        self.assertEqual(pr_review.decide_event(self.review("P0")), "REQUEST_CHANGES")
        self.assertEqual(pr_review.decide_event(self.review("P2", "P1")), "REQUEST_CHANGES")

    def test_non_blocking_findings_approve(self):
        self.assertEqual(pr_review.decide_event(self.review("P2", "P3")), "APPROVE")

    def test_model_verdict_alone_can_request_changes(self):
        self.assertEqual(pr_review.decide_event(self.review(verdict="request_changes")), "REQUEST_CHANGES")


class BodyTests(unittest.TestCase):
    def test_body_lists_findings_with_locations(self):
        review = {
            "summary": "Кратко.",
            "verdict": "request_changes",
            "findings": [
                {"severity": "P1", "file": "src/b.rs", "line": 7, "claim": "вторая", "evidence": "e2"},
                {"severity": "P0", "file": "src/a.rs", "line": None, "claim": "первая", "evidence": "e1"},
            ],
        }
        body = pr_review.review_body(review, "REQUEST_CHANGES")
        self.assertIn("Кратко.", body)
        self.assertIn("src/a.rs", body)
        self.assertIn("src/b.rs:7", body)
        self.assertLess(body.index("P0 — `src/a.rs`"), body.index("P1 — `src/b.rs:7`"))
        for boilerplate in ("Автоматическое", "Ревьюер", "gemini-4-argon", "<!--"):
            self.assertNotIn(boilerplate, body)

    def test_approve_without_findings_carries_no_body(self):
        review = {"summary": "Кратко.", "verdict": "approve", "findings": []}
        self.assertEqual(pr_review.review_body(review, "APPROVE"), "")

    def test_verdict_only_request_changes_keeps_the_summary(self):
        review = {"summary": "Нужно поправить.", "verdict": "request_changes", "findings": []}
        self.assertEqual(pr_review.review_body(review, "REQUEST_CHANGES"), "Нужно поправить.")

    def test_body_is_capped(self):
        review = {
            "summary": "s" * 1000,
            "verdict": "approve",
            "findings": [
                {"severity": "P3", "file": "a.rs", "line": 1, "claim": "c" * 2000, "evidence": "e" * 2000}
                for _ in range(40)
            ],
        }
        body = pr_review.review_body(review, "APPROVE")
        self.assertLessEqual(len(body), pr_review.MAX_REVIEW_BODY_CHARS + 40)
        self.assertIn("[ревью обрезано", body)


class PromptTests(unittest.TestCase):
    def test_prompt_carries_agents_diff_and_body_without_truncation(self):
        big_body = "b" * 20_000
        big_diff = "+line\n" * 30_000
        prompt = pr_review.build_prompt(pull(body=big_body), big_diff, "# AGENTS\nrule", "gemini-4-argon")
        self.assertIn("Pull request #31", prompt)
        self.assertIn("# AGENTS.md", prompt)
        self.assertIn(big_body, prompt)
        self.assertIn(big_diff, prompt)
        self.assertIn("gemini-4-argon", prompt)

    def test_missing_agents_file_is_not_fatal(self):
        self.assertEqual(pr_review.read_text("/nonexistent/AGENTS.md"), "")

    def test_select_guides_and_load_guides_vacuum_all_project_rules_in_full(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "docs" / "guides").mkdir(parents=True)
            (root / "docs" / "adr").mkdir(parents=True)
            comm_text = "comm-" + ("x" * 30_000)
            chat_text = "chat-" + ("y" * 60_000)
            adr_text = "adr-" + ("z" * 20_000)
            (root / "docs" / "communication-guide.md").write_text(comm_text, encoding="utf-8")
            (root / "docs" / "guides" / "chat.md").write_text(chat_text, encoding="utf-8")
            (root / "docs" / "adr" / "001-test.md").write_text(adr_text, encoding="utf-8")
            guides = pr_review.select_guides(root=tmp)
            self.assertEqual(
                guides,
                [
                    "docs/communication-guide.md",
                    "docs/guides/chat.md",
                    "docs/adr/001-test.md",
                ],
            )
            loaded = dict(pr_review.load_guides(root=tmp))
            self.assertEqual(loaded["docs/communication-guide.md"], comm_text)
            self.assertEqual(loaded["docs/guides/chat.md"], chat_text)
            self.assertEqual(loaded["docs/adr/001-test.md"], adr_text)

    def test_prompt_renders_preloaded_guides(self):
        prompt = pr_review.build_prompt(
            pull(),
            "+line\n",
            "# AGENTS",
            "gemini-4-argon",
            guides=[("docs/guides/security.md", "pin public IPv4")],
        )
        self.assertIn("# docs/guides/security.md (доверенный контекст из базовой ревизии)\npin public IPv4", prompt)


class GatewayTests(unittest.TestCase):
    def test_gateway_returns_completion_and_enforces_deadline(self):
        seen_payloads = []
        seen_timeouts = []

        def fake_request(url, *, token, method="GET", payload=None, accept="", timeout=60):
            seen_payloads.append(payload)
            seen_timeouts.append(timeout)
            return 200, json.dumps({"choices": [{"message": {"role": "assistant", "content": json.dumps(CLEAN)}}]}), {}

        original = pr_review._request
        pr_review._request = fake_request
        try:
            gateway = pr_review.Gateway(api_key="k", timeout=3600)
            answer = gateway.complete("review this")
            self.assertEqual(json.loads(answer), CLEAN)
            self.assertEqual(len(seen_payloads), 1)
            self.assertNotIn("tools", seen_payloads[0])
            self.assertGreater(seen_timeouts[0], 3500)

            expired = pr_review.Gateway(api_key="k", timeout=-1)
            with self.assertRaises(pr_review.ReviewError):
                expired.complete("review this")
        finally:
            pr_review._request = original
class RunTests(unittest.TestCase):
    def test_clean_review_is_approved_and_submitted(self):
        github = FakeGitHub()
        result = reviewer(github).run()
        self.assertTrue(result["submitted"])
        self.assertEqual(github.submitted[0]["event"], "APPROVE")
        self.assertEqual(github.submitted[0]["commit_id"], "a" * 40)

    def test_blocking_finding_requests_changes(self):
        github = FakeGitHub()
        answer = json.dumps({
            "summary": "s",
            "verdict": "approve",
            "findings": [{"severity": "P1", "file": "src/chat.rs", "line": 3, "claim": "c", "evidence": "e"}],
        })
        result = reviewer(github, answer=answer).run()
        self.assertEqual(result["event"], "REQUEST_CHANGES")
        self.assertEqual(github.submitted[0]["event"], "REQUEST_CHANGES")

    def test_missing_token_skips_without_any_api_call(self):
        github = FakeGitHub(token="")
        self.assertFalse(reviewer(github).run()["submitted"])
        self.assertEqual(github.submitted, [])

    def test_draft_and_dependabot_and_self_authored_and_already_reviewed_are_skipped(self):
        draft = reviewer(FakeGitHub(pull_value=pull(draft=True)))
        self.assertIn("draft", draft.run()["skipped"])
        dependabot = reviewer(FakeGitHub(pull_value=pull(user={"login": "dependabot[bot]"})))
        self.assertIn("dependabot", dependabot.run()["skipped"])
        own = reviewer(FakeGitHub(login="int8-ptr"))
        self.assertIn("author", own.run()["skipped"])
        seen = reviewer(FakeGitHub(reviews=[{"user": {"login": "Maksut-Reviewer"}, "commit_id": "a" * 40}]))
        self.assertIn("already reviewed", seen.run()["skipped"])

    def test_review_at_another_head_sha_or_forced_does_not_skip(self):
        github = FakeGitHub(reviews=[{"user": {"login": "maksut-reviewer"}, "commit_id": "b" * 40}])
        self.assertTrue(reviewer(github).run()["submitted"])
        forced = FakeGitHub(reviews=[{"user": {"login": "maksut-reviewer"}, "commit_id": "a" * 40}])
        self.assertTrue(reviewer(forced, force=True).run()["submitted"])
    def test_empty_diff_is_skipped(self):
        self.assertIn("empty diff", reviewer(FakeGitHub(diff=" \n")).run()["skipped"])

    def test_invalid_model_answer_is_retried_once_then_fails(self):
        github = FakeGitHub()
        instance = reviewer(github, answer=["not json", "still not json"])
        with self.assertRaises(pr_review.ReviewError):
            instance.run()
        self.assertEqual(github.submitted, [])

    def test_retry_can_recover(self):
        github = FakeGitHub()
        answer = json.dumps({"summary": "s", "verdict": "approve", "findings": []})
        instance = reviewer(github, answer=["nope", answer])
        self.assertTrue(instance.run()["submitted"])

    def test_large_diff_is_reviewed_in_chunks_and_findings_are_merged(self):
        line = "+x" + ("y" * 98) + "\n"
        per_file = pr_review.MAX_DIFF_CHUNK_CHARS // 2
        body = line * (per_file // len(line))
        diff = (
            f"diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n{body}"
            f"diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n{body}"
        )
        answers = [
            json.dumps({"summary": "часть 1", "verdict": "approve",
                        "findings": [{"severity": "P2", "file": "a.rs", "claim": "c1"}]}),
            json.dumps({"summary": "часть 2", "verdict": "request_changes",
                        "findings": [{"severity": "P1", "file": "b.rs", "claim": "c2"}]}),
        ]
        prompts = []

        def complete(prompt):
            prompts.append(prompt)
            return answers.pop(0)

        github = FakeGitHub(diff=diff)
        instance = pr_review.Reviewer(
            github=github, complete=complete, repo="labi-le/maksut", number=31,
            model="gemini-4-argon", log=lambda message: None,
        )
        result = instance.run()
        self.assertEqual(len(prompts), 2)
        self.assertIn("часть 1 из 2", prompts[0])
        self.assertIn("часть 2 из 2", prompts[1])
        self.assertEqual(result["event"], "REQUEST_CHANGES")
        body = github.submitted[0]["body"]
        self.assertIn("a.rs", body)
        self.assertIn("b.rs", body)

    def test_dry_run_does_not_submit(self):
        github = FakeGitHub()
        with redirect_stdout(io.StringIO()) as printed:
            result = reviewer(github, dry_run=True).run()
        self.assertTrue(result["dry_run"])
        self.assertEqual(github.submitted, [])
        self.assertIn('"event": "APPROVE"', printed.getvalue())


class MainTests(unittest.TestCase):
    def test_missing_repository_or_number_fails(self):
        with redirect_stderr(io.StringIO()):
            self.assertEqual(pr_review.main({}), 1)
            self.assertEqual(pr_review.main({"GITHUB_REPOSITORY": "labi-le/maksut"}), 1)

    def test_missing_token_exits_zero_without_network(self):
        with redirect_stderr(io.StringIO()) as log:
            code = pr_review.main({"GITHUB_REPOSITORY": "labi-le/maksut", "PR_NUMBER": "31"})
        self.assertEqual(code, 0)
        self.assertIn("GH_TOKEN is empty", log.getvalue())

    def test_missing_api_key_fails(self):
        with redirect_stderr(io.StringIO()):
            self.assertEqual(
                pr_review.main({"GITHUB_REPOSITORY": "labi-le/maksut", "PR_NUMBER": "31", "GH_TOKEN": "t"}),
                1,
            )


if __name__ == "__main__":
    unittest.main()
