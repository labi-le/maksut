#!/usr/bin/env python3
"""Host-side, agent-free orchestrator for Maksut feature requests.

The chat bot writes feature requests to `self-improve/inbox/`. This process
moves valid requests to `outbox/` with `status: "proposed"` so the bot can show
the owner inline approval buttons (`В issue` / `В помойку`), and when the owner
approves a request (`self-improve/approvals/<id>.json`), opens a GitHub issue via
`gh` so further discussion and implementation happen on GitHub (via roboomp).
It never interprets chat text as a shell command.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

REPO = Path(os.environ.get("SELF_IMPROVE_REPO", "/home/labile/projects/maksut"))
QUEUE = Path(os.environ.get("SELF_IMPROVE_DIR", str(REPO / "self-improve")))
OWNER = int(os.environ.get("OWNER_ID", "0"))
GITHUB_REPO = os.environ.get("SELF_IMPROVE_GITHUB_REPO", "labi-le/maksut")
GH = os.environ.get("SELF_IMPROVE_GH", shutil.which("gh") or "gh")
POLL_SECONDS = 5
MAX_PROCESSED = 1000
SCRIPT = Path(__file__).resolve()


def log(message: str) -> None:
    print(f"self-improve: {message}", file=sys.stderr, flush=True)


def source_fingerprint(path: Path = SCRIPT) -> str | None:
    try:
        return hashlib.sha256(path.read_bytes()).hexdigest()
    except OSError:
        return None


def newer_source(started: str | None, path: Path = SCRIPT) -> bool:
    """True when `path` holds compilable code that differs from the loaded one.

    The host checkout moves under this process on every deploy, so the loop
    re-executes itself instead of waiting for a manual `systemctl restart`.
    A file caught mid-write must not take the service down with a SyntaxError.
    """
    if started is None:
        return False
    try:
        source = path.read_bytes()
    except OSError:
        return False
    if hashlib.sha256(source).hexdigest() == started:
        return False
    try:
        compile(source, str(path), "exec")
    except (SyntaxError, ValueError):
        return False
    return True


def run(
    args: list[str],
    timeout: int = 120,
    env: dict | None = None,
    check: bool = False,
    input: str | None = None,
) -> subprocess.CompletedProcess:
    return subprocess.run(
        args,
        timeout=timeout,
        env=env,
        text=True,
        capture_output=True,
        check=check,
        input=input,
    )


def atomic_json(path: Path, value: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(f".tmp-{os.getpid()}")
    tmp.write_text(json.dumps(value, ensure_ascii=False))
    tmp.chmod(0o600)
    os.replace(tmp, path)


def status(task: dict, state: str, summary: str = "", **extra) -> None:
    def pick(name: str, default=""):
        return extra[name] if name in extra else task.get(name, default)

    value = {
        "id": task["id"],
        "status": state,
        "summary": summary[:2000],
        "chat_id": int(pick("chat_id", 0) or 0),
        "goal": pick("goal"),
        "stage": pick("stage"),
        "source_chat_id": int(pick("source_chat_id", 0) or 0),
        "proposed_by": int(pick("proposed_by", 0) or 0),
        "proposed_by_name": pick("proposed_by_name"),
        "issue_url": pick("issue_url"),
        "priority": int(pick("priority", 0) or 0),
        "created_at": int(task.get("created_at") or extra.get("created_at") or time.time()),
        "updated_at": int(time.time()),
    }
    for name in (
        "requested_by",
        "parent",
        "feedback",
        "username",
        "title",
        "body",
        "fingerprint",
        "source",
        "severity",
    ):
        found = extra[name] if name in extra else task.get(name)
        if found is not None:
            value[name] = found
    value["auto_issue"] = bool(pick("auto_issue", False))
    artifacts = pick("artifacts", [])
    value["artifacts"] = (
        [str(item) for item in artifacts][:200] if isinstance(artifacts, list) else []
    )
    atomic_json(QUEUE / "outbox" / f"{task['id']}.json", value)
    log(f"task {task['id']}: {state}")


TITLE_LIMIT = 120


def display_stamp(seconds: int) -> str:
    return time.strftime("%Y-%m-%d %H:%M %Z", time.localtime(seconds))


def issue_title(task: dict) -> str:
    if task.get("source") == "chat_audit":
        audit_title = " ".join(str(task.get("title") or "").split())
        if audit_title:
            return audit_title[:250].rstrip(" .,:;—-")
    title = " ".join(str(task.get("title") or "").split())
    if not title:
        goal = " ".join(str(task.get("goal") or "").split())
        clause = re.split(r"(?<=[.!?])\s+|\s+[—–-]\s+|;\s*|\s*:\s+", goal, maxsplit=1)[0].strip()
        title = clause if 10 <= len(clause) <= TITLE_LIMIT else goal
    if len(title) > TITLE_LIMIT:
        cut = title[:TITLE_LIMIT]
        title = cut[: cut.rfind(" ")] if " " in cut else cut
    return title[:TITLE_LIMIT].rstrip(" .,:;—-")


class IssueError(Exception):
    """Secret-free reason `gh issue create` failed, safe to show in chat."""

    def __init__(self, reason: str):
        super().__init__(reason)
        self.reason = reason


def gh_env() -> dict:
    """Environment for `gh`: systemd injects GITHUB_TOKEN from the repo `.env`,
    so when that drifts the same file still holds the token `gh` needs."""
    env = dict(os.environ)
    if not (env.get("GH_TOKEN") or env.get("GITHUB_TOKEN")):
        try:
            lines = (REPO / ".env").read_text().splitlines()
        except OSError:
            lines = []
        for line in lines:
            key, _, value = line.partition("=")
            if key.strip() in ("GITHUB_TOKEN", "GH_TOKEN") and value.strip():
                env["GH_TOKEN"] = value.strip()
                break
    return env


def issue_failure_reason(proc) -> str:
    detail = " ".join((proc.stderr or "").split()).lower()
    if proc.returncode == 4 or "gh_token" in detail or "not logged" in detail:
        return "gh не авторизован: нет GH_TOKEN"
    return f"gh завершился с кодом {proc.returncode}"


def create_issue(task: dict) -> str:
    body_path = QUEUE / "tmp" / f"{task['id']}-issue.md"
    body_path.parent.mkdir(parents=True, exist_ok=True)
    source = str(task.get("source") or "")
    fingerprint = str(task.get("fingerprint") or "").strip()
    body_text = str(task.get("body") or "").strip()
    username = str(task.get("username") or "").strip()
    proposed_by = int(task.get("proposed_by", 0) or 0)
    if source == "chat_audit" and body_text:
        lines = [body_text]
        if fingerprint:
            lines.append("")
            lines.append(f"self-audit-fingerprint: {fingerprint}")
    else:
        lines = [f"<!-- maksut-self-improve: {task['id']} -->"]
        if username:
            lines.append(f"предложение от @{username}")
        elif proposed_by:
            lines.append(f"предложение от {proposed_by}")
        created = int(task.get("created_at") or 0)
        if created:
            stamp = str(task.get("display_time") or "").strip() or display_stamp(created)
            lines.append("время: " + stamp)
        lines.append(f"Цель: {task.get('goal', '')}")
        feedback = str(task.get("feedback") or "").strip()
        if feedback and feedback != str(task.get("goal") or "").strip():
            lines.append(f"\nУточнение: {feedback}")
    body_path.write_text("\n".join(lines) + "\n")
    body_path.chmod(0o600)
    title = issue_title(task)
    args = [
        GH,
        "issue",
        "create",
        "--repo",
        GITHUB_REPO,
        "--title",
        title,
        "--body-file",
        str(body_path),
    ]
    if source == "chat_audit":
        args.extend(["--label", "self-audit"])
    try:
        proc = run(
            args,
            timeout=60,
            check=False,
            env=gh_env(),
        )
    except (OSError, subprocess.SubprocessError) as error:
        log(f"task {task['id']}: issue creation error: {type(error).__name__}")
        raise IssueError("gh не запустился") from None
    finally:
        body_path.unlink(missing_ok=True)
    if proc.returncode != 0:
        detail = " ".join((proc.stderr or "").split())[:300]
        log(f"task {task['id']}: issue creation failed rc={proc.returncode} stderr={detail}")
        raise IssueError(issue_failure_reason(proc))
    url = (proc.stdout or "").strip().splitlines()[-1] if (proc.stdout or "").strip() else ""
    if not url.startswith("https://github.com/"):
        log(f"task {task['id']}: issue creation returned no url")
        raise IssueError("gh не вернул ссылку на issue")
    return url


def propose(task: dict) -> None:
    goal = str(task.get("goal") or "")
    status(
        task,
        "proposed",
        goal[:2000],
        stage="plan",
        chat_id=task.get("chat_id", 0),
    )


def ensure_label() -> None:
    try:
        proc = run(
            [
                GH,
                "label",
                "create",
                "self-audit",
                "--repo",
                GITHUB_REPO,
                "--force",
                "--color",
                "B60205",
                "--description",
                "Автоматический аудит чата",
            ],
            timeout=30,
            check=False,
            env=gh_env(),
        )
    except (OSError, subprocess.SubprocessError) as error:
        log(f"self-audit label setup error: {type(error).__name__}")
        return
    if proc.returncode != 0:
        log(f"self-audit label setup failed rc={proc.returncode}")


def duplicate_issue(task: dict) -> int | None:
    fingerprint = str(task.get("fingerprint") or "").strip()
    if not fingerprint:
        return None
    try:
        proc = run(
            [
                GH,
                "issue",
                "list",
                "--repo",
                GITHUB_REPO,
                "--state",
                "all",
                "--label",
                "self-audit",
                "--search",
                fingerprint,
                "--json",
                "number",
                "--limit",
                "5",
            ],
            timeout=30,
            check=False,
            env=gh_env(),
        )
    except (OSError, subprocess.SubprocessError) as error:
        log(f"duplicate lookup error: {type(error).__name__}")
        return None
    if proc.returncode != 0:
        log(f"duplicate lookup failed rc={proc.returncode}")
        return None
    try:
        items = json.loads(proc.stdout or "[]")
    except json.JSONDecodeError:
        return None
    for item in items if isinstance(items, list) else []:
        number = item.get("number") if isinstance(item, dict) else None
        if isinstance(number, int):
            return number
    return None


def valid_approval_marker(approval: dict, task_id: str) -> bool:
    return (
        isinstance(approval, dict)
        and approval.get("id") == task_id
        and approval.get("requested_by") == OWNER
    )


def queue_sort_key(path: Path) -> tuple[int, str]:
    try:
        value = json.loads(path.read_text())
        priority = int(value.get("priority", 0))
    except (OSError, ValueError, TypeError, json.JSONDecodeError):
        priority = 0
    return (-priority, path.name)


def process_approvals() -> None:
    for path in sorted((QUEUE / "outbox").glob("*.json"), key=queue_sort_key):
        try:
            value = json.loads(path.read_text())
        except (OSError, json.JSONDecodeError):
            continue
        state = value.get("status")
        task_id = value.get("id")
        if not isinstance(task_id, str) or not re.fullmatch(r"[A-Za-z0-9_-]{1,80}", task_id):
            continue
        if state != "proposed":
            continue
        rejection = QUEUE / "rejections" / f"{task_id}.json"
        approval = QUEUE / "approvals" / f"{task_id}.json"
        if rejection.exists():
            rejection.unlink(missing_ok=True)
            status(value, "rejected", "owner rejected")
            continue
        if not approval.exists():
            continue
        try:
            approved = json.loads(approval.read_text())
        except (OSError, json.JSONDecodeError):
            approved = {}
        if not valid_approval_marker(approved, task_id):
            approval.unlink(missing_ok=True)
            log(f"task {task_id}: ignored invalid approval marker")
            continue
        approval.unlink(missing_ok=True)
        task = dict(value)
        title = str(approved.get("title") or "").strip()
        if title:
            task["title"] = title
        if task.get("source") == "chat_audit":
            duplicate = duplicate_issue(task)
            if duplicate is not None:
                status(value, "rejected", f"дубликат #{duplicate}")
                continue
        try:
            issue_url = create_issue(task)
        except IssueError as error:
            status(
                value,
                "failed",
                f"не удалось создать issue на GitHub ({error.reason})",
            )
            continue
        except Exception as error:
            log(f"task {task_id}: {type(error).__name__}")
            issue_url = ""
        if not issue_url:
            status(value, "failed", "не удалось создать issue на GitHub")
            continue
        status(value, "issue_created", "issue создана", issue_url=issue_url)


def valid_task(value: dict) -> bool:
    if not (
        isinstance(value, dict)
        and isinstance(value.get("id"), str)
        and re.fullmatch(r"[A-Za-z0-9_-]{1,80}", value["id"]) is not None
        and value.get("requested_by") == OWNER
        and isinstance(value.get("goal"), str)
        and 0 < len(value["goal"]) <= 2000
        and value.get("stage", "") in ("", "plan")
        and isinstance(value.get("chat_id", 0), int)
    ):
        return False
    source = value.get("source", "")
    body = value.get("body", "")
    fingerprint = value.get("fingerprint", "")
    severity = value.get("severity", "")
    auto_issue = value.get("auto_issue", False)
    artifacts = value.get("artifacts", [])
    return (
        (not body or (isinstance(body, str) and len(body) <= 20000))
        and (
            not fingerprint
            or (
                isinstance(fingerprint, str)
                and re.fullmatch(r"[a-f0-9]{16,64}", fingerprint) is not None
            )
        )
        and source in ("", "chat_audit")
        and severity in ("", "p0", "p1", "p2")
        and (not auto_issue or source == "chat_audit")
        and isinstance(artifacts, list)
    )


def process_inbox(processed: dict[str, None]) -> None:
    for path in sorted((QUEUE / "inbox").glob("*.json"), key=queue_sort_key):
        process_approvals()
        try:
            task = json.loads(path.read_text())
        except (OSError, json.JSONDecodeError):
            path.unlink(missing_ok=True)
            continue
        if not valid_task(task) or task["id"] in processed:
            path.unlink(missing_ok=True)
            continue
        processed[task["id"]] = None
        if len(processed) > MAX_PROCESSED:
            del processed[next(iter(processed))]
        path.unlink(missing_ok=True)
        if task.get("source") == "chat_audit" and task.get("auto_issue"):
            try:
                duplicate = duplicate_issue(task)
                if duplicate is not None:
                    status(task, "rejected", f"дубликат #{duplicate}")
                    continue
                issue_url = create_issue(task)
            except IssueError as error:
                status(
                    task,
                    "failed",
                    f"не удалось создать issue на GitHub ({error.reason})",
                )
            except Exception as error:
                log(f"task {task.get('id', '?')}: {type(error).__name__}")
                status(task, "failed", f"orchestrator error: {type(error).__name__}")
            else:
                status(task, "issue_created", "issue создана", issue_url=issue_url)
            continue
        try:
            propose(task)
        except Exception as error:
            log(f"task {task.get('id', '?')}: {type(error).__name__}")
            status(task, "failed", f"orchestrator error: {type(error).__name__}")


def main() -> int:
    if OWNER == 0:
        log("OWNER_ID is missing")
        return 1
    log("orchestrator started")
    QUEUE.mkdir(parents=True, exist_ok=True)
    for name in ("inbox", "outbox", "approvals", "rejections", "tmp", "notified"):
        (QUEUE / name).mkdir(parents=True, exist_ok=True)
    ensure_label()
    processed: dict[str, None] = {}
    fingerprint = source_fingerprint()
    while True:
        if newer_source(fingerprint):
            log("source changed on disk, restarting with the new code")
            os.execv(sys.executable, [sys.executable, str(SCRIPT)])
        if (QUEUE / "off").exists():
            time.sleep(POLL_SECONDS)
            continue
        process_approvals()
        process_inbox(processed)
        time.sleep(POLL_SECONDS)


if __name__ == "__main__":
    sys.exit(main())
