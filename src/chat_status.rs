use crate::chat_sanitize;
use crate::self_improve::{redact_secret, short_task_id};
use crate::{Completion, KIND_STATUS_REPAIR, UsageSite};
use serde_json::Value;

/// Russian label for a task status value.
fn status_label(status: &str) -> &'static str {
    match status {
        "queued" => "в очереди",
        "proposed" => "ждёт решения владельца",
        "approved_pending_issue" => "одобрена, создание issue не подтверждено",
        "issue_created" => "issue создана",
        "planned" => "план готов",
        "deployed" => "задеплоено",
        "failed" => "провалено",
        "rejected" => "отклонено",
        _ => "неизвестно",
    }
}

/// Resolves stored state, recorded decisions, and legacy issue links into one
/// effective status.
fn task_effective_status(task: &Value) -> &'static str {
    let status = task.get("status").and_then(Value::as_str).unwrap_or("");
    match status {
        "queued" => "queued",
        "proposed" | "planned" if task_issue_url(task).is_some() => "issue_created",
        "proposed" => match task.get("already_decided").and_then(Value::as_str) {
            Some("approve") => "approved_pending_issue",
            Some("reject") => "rejected",
            _ => "proposed",
        },
        "planned" => "planned",
        "issue_created" => "issue_created",
        "deployed" => "deployed",
        "failed" => "failed",
        "rejected" => "rejected",
        _ => "unknown",
    }
}

/// Label for a stored task, including recorded decisions and legacy issue links.
fn task_status_label(task: &Value) -> String {
    status_label(task_effective_status(task)).to_owned()
}

/// `: goal` suffix appended to a task line, empty when there is no goal.
fn task_goal_suffix(task: &Value) -> String {
    let goal = task
        .get("goal")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if goal.is_empty() {
        String::new()
    } else {
        format!(": {goal}")
    }
}

/// The GitHub issue URL of a task, when it has one.
fn task_issue_url(task: &Value) -> Option<&str> {
    task.get("issue_url")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("https://github.com/"))
}

/// Detailed per-task answer with issue links and totals.
fn status_details_answer(tasks: &[Value], overview: Option<&Value>) -> String {
    if tasks.is_empty() {
        return "Очередь пуста".to_owned();
    }
    if let [task] = tasks {
        let id = task.get("id").and_then(Value::as_str).unwrap_or("без id");
        let mut line = format!(
            "#{}: {}{}",
            short_task_id(id),
            task_status_label(task),
            task_goal_suffix(task)
        );
        if let Some(url) = task_issue_url(task) {
            line.push('\n');
            line.push_str(url);
        }
        return line;
    }
    let mut lines = vec!["Очередь".to_owned()];
    for task in tasks {
        let Some(status) = task.get("status").and_then(Value::as_str) else {
            continue;
        };
        if !matches!(status, "queued" | "proposed" | "issue_created") {
            continue;
        }
        let id = task.get("id").and_then(Value::as_str).unwrap_or("без id");
        lines.push(format!(
            "• #{} — {}{}",
            short_task_id(id),
            task_status_label(task),
            task_goal_suffix(task)
        ));
        if let Some(url) = task_issue_url(task) {
            lines.push(format!("  {url}"));
        }
    }
    if lines.len() == 1 {
        lines.push("• активных нет".to_owned());
    }
    status_totals(&mut lines, tasks, overview);
    lines.join("\n")
}

/// Compact answer listing only active queue entries.
fn status_summary_answer(tasks: &[Value], overview: Option<&Value>) -> String {
    let mut lines = vec!["Очередь".to_owned()];
    let mut active = 0_u32;
    for task in tasks {
        let Some(status) = task.get("status").and_then(Value::as_str) else {
            continue;
        };
        if !matches!(status, "queued" | "proposed") {
            continue;
        }
        let id = task.get("id").and_then(Value::as_str).unwrap_or("без id");
        lines.push(format!(
            "• #{} — {}",
            short_task_id(id),
            task_status_label(task)
        ));
        active = active.saturating_add(1_u32);
    }
    if active == 0_u32 {
        lines.push("• активных нет".to_owned());
    }
    status_totals(&mut lines, tasks, overview);
    lines.join("\n")
}

/// Answer listing the issue links of relevant tasks.
fn status_links_answer(tasks: &[Value]) -> String {
    let mut links = Vec::new();
    for task in tasks {
        let Some(status) = task.get("status").and_then(Value::as_str) else {
            continue;
        };
        if !matches!(status, "issue_created" | "planned" | "proposed") {
            continue;
        }
        let Some(url) = task_issue_url(task) else {
            continue;
        };
        let id = task.get("id").and_then(Value::as_str).unwrap_or("без id");
        links.push(format!(
            "#{} — {}{}\n{url}",
            short_task_id(id),
            task_status_label(task),
            task_goal_suffix(task)
        ));
    }
    if links.is_empty() {
        "Ссылок на issue нет.".to_owned()
    } else {
        format!("Ссылки на issue:\n\n{}", links.join("\n\n"))
    }
}

/// Append the per-status totals block to `lines`.
fn status_totals(lines: &mut Vec<String>, tasks: &[Value], overview: Option<&Value>) {
    let mut totals = Vec::new();
    for (status, label) in [
        ("issue_created", "В issue"),
        ("planned", "План готов"),
        ("deployed", "Задеплоено"),
        ("failed", "Провалено"),
        ("rejected", "Отклонено"),
    ] {
        let count = overview
            .and_then(|value| value.get("counts"))
            .and_then(|counts| counts.get(status))
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                let matched = tasks
                    .iter()
                    .filter(|task| {
                        let raw = task.get("status").and_then(Value::as_str).unwrap_or("");
                        let has_issue = task
                            .get("issue_url")
                            .and_then(Value::as_str)
                            .is_some_and(|url| !url.trim().is_empty());
                        let effective = if raw == "planned" && has_issue {
                            "issue_created"
                        } else {
                            raw
                        };
                        effective == status
                    })
                    .count();
                u64::try_from(matched).unwrap_or_default()
            });
        if count > 0 {
            totals.push(format!("{label}: {count}"));
        }
    }
    if !totals.is_empty() {
        lines.push(String::new());
        lines.push("Итоги".to_owned());
        lines.push(totals.join(" · "));
    }
}

/// Deterministic status answer for the requested view.
pub(crate) fn status_answer(snapshot: &Value, overview: Option<&Value>, view: &str) -> String {
    let tasks = snapshot
        .get("tasks")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if tasks.is_empty() {
        return snapshot.get("error").and_then(Value::as_str).map_or_else(
            || "Очередь пуста".to_owned(),
            |error| format!("Не вижу: {error}"),
        );
    }
    let selected = match view {
        "links" => "links",
        "summary" => "summary",
        _ => "details",
    };
    tracing::debug!(view = selected, items = tasks.len(), "status view selected");
    match view {
        "links" => status_links_answer(tasks),
        "summary" => status_summary_answer(tasks, overview),
        _ => status_details_answer(tasks, overview),
    }
}

/// Whether a line mentions a task id.
fn task_matches_line(task: &Value, line: &str) -> bool {
    let Some(id) = task.get("id").and_then(Value::as_str) else {
        return false;
    };
    if line.contains(id) {
        return true;
    }
    let short = short_task_id(id);
    short != id && line.contains(&format!("#{short}"))
}

/// Whether `lower` contains `needle` without an immediately preceding negation.
fn unnegated_contains(lower: &str, needle: &str) -> bool {
    for (index, _) in lower.match_indices(needle) {
        let prefix = lower.get(..index).unwrap_or("");
        let negated = prefix.ends_with("не ") || prefix.ends_with("not ") || prefix.ends_with("не");
        let suffix = lower
            .get(index.saturating_add(needle.len())..)
            .unwrap_or("");
        // "одобрение" is a status noun, not an approval claim.
        if negated || (needle == "одобрен" && suffix.starts_with('и')) {
            continue;
        }
        return true;
    }
    false
}

/// Status values claimed by a line, skipping negated mentions.
fn status_claims(line: &str) -> Vec<&'static str> {
    let lower = line.to_lowercase();
    let mut claims = Vec::new();
    for (needle, status) in [
        ("задепло", "deployed"),
        ("провал", "failed"),
        ("отклон", "rejected"),
        ("в очереди", "queued"),
        ("issue создана", "issue_created"),
        ("issue уже создана", "issue_created"),
        ("ишью создана", "issue_created"),
        ("ишью уже создана", "issue_created"),
        ("план готов", "planned"),
        ("ждёт решения", "proposed"),
        ("ждет решения", "proposed"),
        ("создаётся", "creating_issue"),
        ("создается", "creating_issue"),
        ("одобрен", "approved_pending_issue"),
        ("одобрение записано", "approved_pending_issue"),
        ("deployed", "deployed"),
        ("failed", "failed"),
        ("rejected", "rejected"),
        ("queued", "queued"),
        ("issue_created", "issue_created"),
        ("planned", "planned"),
        ("proposed", "proposed"),
    ] {
        if unnegated_contains(&lower, needle) && !claims.contains(&status) {
            claims.push(status);
        }
    }
    claims
}

/// Whether a line references an id, plan, or issue not present in `tasks`.
fn status_line_has_unknown_reference(line: &str, tasks: &[Value]) -> bool {
    for raw in line.split_whitespace() {
        let token = raw.trim_matches(|ch: char| {
            matches!(
                ch,
                '(' | ')' | '[' | ']' | '{' | '}' | ',' | '.' | ';' | ':'
            )
        });
        if let Some(rest) = token.strip_prefix('#') {
            let looks_like_id = rest.starts_with("propose-")
                || (rest.len() >= 4 && rest.chars().all(|ch| ch.is_ascii_digit()));
            if looks_like_id {
                let known = tasks.iter().any(|task| {
                    task.get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| short_task_id(id) == rest || id == rest)
                });
                if !known {
                    return true;
                }
            }
        }
        if (token.starts_with("plan-") || token.starts_with("propose-"))
            && !tasks
                .iter()
                .any(|task| task.get("id").and_then(Value::as_str) == Some(token))
        {
            return true;
        }
        if token.starts_with("https://github.com/")
            && !tasks.iter().any(|task| task_issue_url(task) == Some(token))
        {
            return true;
        }
    }
    false
}

/// Whether the line is only a short clarification question.
fn is_clarification_question(line: &str) -> bool {
    line.ends_with('?')
        && !line.contains('.')
        && !line.contains('!')
        && !line.contains(';')
        && !line.contains("http://")
        && !line.contains("https://")
}

/// Whether a non-question line claims the queue is empty.
fn status_line_claims_emptiness(line: &str) -> bool {
    if line.contains('?') {
        return false;
    }
    let lower = line.to_lowercase();
    [
        "очередь пуста",
        "пустая очередь",
        "активных нет",
        "нет активных",
        "ничего нет",
        "нет задач",
        "no active",
        "empty",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Whether a status claim is compatible with the effective task state.
fn status_claim_matches(claim: &str, actual: &str) -> bool {
    claim == actual || (claim == "approved_pending_issue" && actual == "issue_created")
}

/// Whether an answer's status claims are supported by the snapshot; questions
/// may test unconfirmed outcomes, while assertions must match stored state.
pub(crate) fn status_answer_grounded(text: &str, snapshot: Option<&Value>, view: &str) -> bool {
    let Some(snapshot_json) = snapshot else {
        return false;
    };
    let tasks = snapshot_json
        .get("tasks")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if text.trim().is_empty() {
        return false;
    }
    let mut has_url = false;
    for line in text.lines() {
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() {
            continue;
        }
        if status_line_has_unknown_reference(trimmed_line, tasks)
            || (!tasks.is_empty() && status_line_claims_emptiness(trimmed_line))
        {
            return false;
        }
        has_url |= trimmed_line.contains("https://github.com/");
        let claims = status_claims(trimmed_line);
        if claims.is_empty() {
            continue;
        }
        let mut matched_any = false;
        let mut primary = None;
        for task in tasks {
            if !task_matches_line(task, trimmed_line) {
                continue;
            }
            matched_any = true;
            let actual = task_effective_status(task);
            match primary {
                Some(value) if value != actual => return false,
                None => primary = Some(actual),
                _ => {}
            }
        }
        if !matched_any {
            if is_clarification_question(trimmed_line) {
                continue;
            }
            let all_match = !tasks.is_empty()
                && claims
                    .iter()
                    .all(|claim| *claim == "approved_pending_issue")
                && tasks.iter().all(|task| {
                    let actual = task_effective_status(task);
                    claims
                        .iter()
                        .all(|claim| status_claim_matches(claim, actual))
                });
            if all_match {
                continue;
            }
            return false;
        }
        let Some(matched_status) = primary else {
            return false;
        };
        if claims
            .iter()
            .any(|claim| !status_claim_matches(claim, matched_status))
        {
            return false;
        }
    }
    view != "links" || has_url || tasks.iter().all(|task| task_issue_url(task).is_none())
}

/// Detailed answers keep their own lines and URLs; the one-line chat style
/// would cut issue links at the 280-character boundary.
pub(crate) fn style_status_reply(text: &str) -> String {
    let mut lines = Vec::new();
    for line in text.lines() {
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() {
            if !lines.is_empty()
                && lines
                    .last()
                    .is_some_and(|last_line: &String| !last_line.is_empty())
            {
                lines.push(String::new());
            }
            continue;
        }
        lines.push(trimmed_line.trim_end_matches(['.', '…']).to_owned());
    }
    while lines.last().is_some_and(String::is_empty) {
        drop(lines.pop());
    }
    lines.join("\n")
}

/// Resolve a status reply, repairing it once against the snapshot if needed.
pub(crate) async fn resolve_status_reply(
    ctx: &crate::ToolContext<'_>,
    state: &mut crate::ToolState,
    messages: &mut Vec<Value>,
    max_tokens: u32,
    content: &str,
) -> Option<String> {
    let fallback = state.status_fallback.take()?;
    let snapshot = state.status_snapshot.as_ref();
    let view = state.status_view.as_str();
    if status_answer_grounded(content, snapshot, view) {
        let styled = style_status_reply(&redact_secret(content, &ctx.chat.api_key));
        tracing::trace!(
            view = %crate::sanitize_text(view),
            redactions = styled.matches("[redacted]").count(),
            "status reply redacted"
        );
        return Some(styled);
    }
    // Let the model correct itself once with the snapshot in context. If it
    // still contradicts the data, deliver the deterministic fallback.
    let repair = format!(
        "Твой предыдущий ответ не сходится с данными feature_status. \
         Ответь ещё раз по этим данным; если данных не хватает, задай один \
         короткий уточняющий вопрос. Данные: {}",
        snapshot.map(Value::to_string).unwrap_or_default(),
    );
    messages.push(serde_json::json!({"role": "system", "content": repair}));
    let repair_request = crate::CompletionRequest::new(messages, ctx.owner, max_tokens)
        .feature_tools(ctx.proposal.is_some());
    let usage_site = UsageSite {
        chat_id: ctx.chat_id,
        user_id: ctx.user_id,
        author_name: ctx.sender_name.to_owned(),
    };
    let repaired = match ctx.chat.complete_with(&repair_request, false, false).await {
        Ok(Completion { message, usage, .. }) => {
            usage_site
                .record(ctx.pool, &ctx.chat.model, KIND_STATUS_REPAIR, usage)
                .await;
            message
                .get("content")
                .and_then(Value::as_str)
                .map(str::trim)
                .map(|candidate| chat_sanitize::strip_raw_tool_call_tags(candidate).0)
        }
        Err(_) => None,
    };
    Some(match repaired {
        Some(candidate) if status_answer_grounded(&candidate, snapshot, view) => {
            style_status_reply(&redact_secret(&candidate, &ctx.chat.api_key))
        }
        _ => fallback,
    })
}
