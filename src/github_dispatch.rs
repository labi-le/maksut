use crate::*;

/// GitHub-specific half of the tool dispatcher: per-reply allowance checks run
/// here, before a call can spend a slot, and only then the request goes to
/// `github_tools`.
pub(crate) async fn run(
    kind: ToolKind,
    args: &Value,
    ctx: &ToolContext<'_>,
    state: &mut ToolState,
) -> String {
    match kind {
        ToolKind::GithubIssue => {
            let output = issue(args, ctx, state).await;
            state.untrusted_sources = true;
            output
        }
        ToolKind::GithubSearch => {
            let output = search(args, ctx, state).await;
            state.untrusted_sources = true;
            output
        }
        ToolKind::GithubComment => comment(args, ctx, state).await,
        ToolKind::WebSearch
        | ToolKind::Research
        | ToolKind::ResearchStatus
        | ToolKind::ResearchCancel
        | ToolKind::ReadUrl
        | ToolKind::ProposeFeature
        | ToolKind::FeatureStatus
        | ToolKind::FeatureConfirmation
        | ToolKind::InspectCode
        | ToolKind::ReadLogs
        | ToolKind::ChatProfile
        | ToolKind::UsageStats
        | ToolKind::RememberSelf
        | ToolKind::ListSelfMemory
        | ToolKind::FindStickers
        | ToolKind::SendSticker
        | ToolKind::ChatSearch
        | ToolKind::ChatIndex
        | ToolKind::SendChatMedia
        | ToolKind::TranscribeImage
        | ToolKind::ChatSettings
        | ToolKind::InlineAccess
        | ToolKind::Python
        | ToolKind::PreviewScheduledTask
        | ToolKind::CreateScheduledTask
        | ToolKind::ListScheduledTasks => "Инструмент недоступен.".to_owned(),
    }
}

/// Models occasionally send a numeric id as a string; both forms address the
/// same issue, so accept either and reject everything else.
fn arg_number(args: &Value) -> Option<u64> {
    let value = args.get("number")?;
    if let Some(number) = value.as_u64() {
        return Some(number);
    }
    value.as_str()?.trim().parse::<u64>().ok()
}

/// The requested target, accepted only when it is a valid GitHub number.
fn valid_target(args: &Value) -> Option<u64> {
    arg_number(args).filter(|number| github_tools::valid_number(*number))
}

/// Fetches one issue or PR without spending more than the per-reply allowance.
async fn issue(args: &Value, ctx: &ToolContext<'_>, state: &mut ToolState) -> String {
    let Some(number) = valid_target(args) else {
        return "укажи номер issue или PR".to_owned();
    };
    if state.github_calls >= config().chat.github_calls_per_reply {
        return "лимит обращений к GitHub на ответ".to_owned();
    }
    state.github_calls = state.github_calls.saturating_add(1);
    ack_lookup(ctx, state);
    let include_comments = args
        .get("include_comments")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let token = github_tools::token_from_env();
    github_tools::issue(
        &config().github,
        token.as_deref(),
        number,
        include_comments,
        ctx.progress,
    )
    .await
}

/// Searches GitHub issues and PRs within the per-reply allowance.
async fn search(args: &Value, ctx: &ToolContext<'_>, state: &mut ToolState) -> String {
    let query = args.get("query").and_then(Value::as_str).unwrap_or("");
    let label = args.get("label").and_then(Value::as_str).unwrap_or("");
    if let Err(reason) = github_tools::validate_search(query, label) {
        return reason;
    }
    if state.github_calls >= config().chat.github_calls_per_reply {
        return "лимит обращений к GitHub на ответ".to_owned();
    }
    state.github_calls = state.github_calls.saturating_add(1);
    ack_lookup(ctx, state);
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(5)
        .clamp(1, 10);
    let filters = github_tools::SearchFilters {
        state: args.get("state").and_then(Value::as_str).unwrap_or("all"),
        label,
        kind: args.get("kind").and_then(Value::as_str).unwrap_or("all"),
        limit: usize::try_from(limit).unwrap_or(10),
    };
    let token = github_tools::token_from_env();
    github_tools::search(
        &config().github,
        token.as_deref(),
        query,
        filters,
        ctx.progress,
    )
    .await
}

/// Posts an owner-only comment within its own per-reply allowance.
async fn comment(args: &Value, ctx: &ToolContext<'_>, state: &mut ToolState) -> String {
    if !ctx.owner {
        return "github_comment доступен только владельцу бота".to_owned();
    }
    let Some(number) = valid_target(args) else {
        return "укажи номер issue или PR".to_owned();
    };
    let body = args.get("body").and_then(Value::as_str).unwrap_or("");
    let token = github_tools::token_from_env();
    if let Err(reason) = github_tools::validate_comment(token.as_deref(), body) {
        return reason;
    }
    if state.github_comment_calls >= config().chat.github_comment_calls_per_reply {
        return "лимит комментариев в GitHub на ответ".to_owned();
    }
    state.github_comment_calls = state.github_comment_calls.saturating_add(1);
    github_tools::comment(
        &config().github,
        token.as_deref(),
        number,
        body,
        ctx.progress,
    )
    .await
}
