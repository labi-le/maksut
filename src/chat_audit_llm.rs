//! One model call for the chat audit and the strict JSONL parser behind it.
//!
//! The prompt owns the search criteria; this module supplies the digest and
//! the sanitized WARN/ERROR block, calls the configured model, and rejects
//! malformed lines without losing the valid ones.

use crate::improve_store::truncate_chars;
use crate::*;
use serde_json::json;

/// Token cap for the audit completion.
pub(crate) const MAX_TOKENS: u32 = 8000;
/// Longest accepted title.
const TITLE_CHARS: usize = 70;
/// Longest accepted artifact.
const ARTIFACT_CHARS: usize = 300;

/// One finding returned by the model.
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub(crate) struct Finding {
    /// `module: symptom`, at most 70 characters.
    #[serde(default)]
    pub title: String,
    /// `p0`, `p1`, or `p2`.
    #[serde(default)]
    pub severity: String,
    /// Stable signature without ids or numbers.
    #[serde(default)]
    pub fingerprint_hint: String,
    /// What the user sees.
    #[serde(default)]
    pub symptom: String,
    /// Message ids, counters, and times taken from the digest.
    #[serde(default)]
    pub evidence: String,
    /// File or function when the digest shows it.
    #[serde(default)]
    pub root_cause: String,
    /// Concrete repair steps.
    #[serde(default)]
    pub fix: String,
    /// Regression tests that must be added.
    #[serde(default)]
    pub tests: String,
    /// Observable acceptance criterion.
    #[serde(default)]
    pub acceptance: String,
    /// Artifacts used to recognise a new occurrence of the same failure.
    #[serde(default)]
    pub artifacts: Vec<String>,
}

/// Model output with the usage that must be billed even when parsing fails.
pub(crate) struct AuditReply {
    /// Valid findings in model order.
    pub findings: Vec<Finding>,
    /// Provider usage for the call.
    pub usage: Option<Usage>,
}

/// Runs one audit completion over `digest` and optional sanitized logs.
///
/// # Errors
///
/// Returns the model failure; an empty or malformed answer is not an error.
pub(crate) async fn complete(
    chat: &ChatConfig,
    digest: &str,
    logs: Option<&str>,
) -> Result<AuditReply, CompleteError> {
    let user = prompt_input(digest, logs);
    let messages = [
        json!({"role": "system", "content": CHAT_AUDIT_PROMPT}),
        json!({"role": "user", "content": user}),
    ];
    let request = CompletionRequest {
        temperature: 0.0,
        ..CompletionRequest::new(&messages, true, MAX_TOKENS)
    };
    let completion = chat.complete_with(&request, false, false).await?;
    let content = completion
        .message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("");
    Ok(AuditReply {
        findings: parse_findings(content),
        usage: completion.usage,
    })
}

/// Builds the user message by placing logs inside the digest data wrapper.
pub(crate) fn prompt_input(digest: &str, logs: Option<&str>) -> String {
    let Some(block) = logs.filter(|block| !block.is_empty()) else {
        return digest.to_owned();
    };
    let Some(split) = digest.rfind("</chat_digest>") else {
        return digest.to_owned();
    };
    let (head, tail) = digest.split_at(split);
    let mut out = String::with_capacity(
        digest
            .len()
            .saturating_add(block.len().saturating_mul(4))
            .saturating_add(48),
    );
    out.push_str(head);
    out.push_str("<chat_logs type=\"data\">\n");
    for ch in block.chars() {
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out.push_str("\n</chat_logs>\n");
    out.push_str(tail);
    out
}

/// Parses JSONL (or one JSON array) into validated findings.
pub(crate) fn parse_findings(text: &str) -> Vec<Finding> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.starts_with('[') {
        return match serde_json::from_str::<Vec<Finding>>(trimmed) {
            Ok(items) => items.into_iter().filter_map(validated).collect(),
            Err(error) => {
                tracing::warn!(%error, "chat audit array parse failed");
                Vec::new()
            }
        };
    }
    let mut findings = Vec::new();
    for line in trimmed.lines() {
        let trimmed_line = line.trim();
        if trimmed_line.is_empty() || trimmed_line.starts_with("```") {
            continue;
        }
        match serde_json::from_str::<Finding>(trimmed_line) {
            Ok(finding) => {
                if let Some(valid) = validated(finding) {
                    findings.push(valid);
                }
            }
            Err(error) => tracing::warn!(%error, "chat audit line skipped"),
        }
    }
    findings
}

/// Trims a finding and drops it when a required field is missing.
fn validated(mut finding: Finding) -> Option<Finding> {
    trim_fields(&mut finding);
    if !has_required_fields(&finding) {
        return None;
    }
    if !has_sections(&finding) {
        tracing::warn!(title = %finding.title, "chat audit finding skipped: incomplete sections");
        return None;
    }
    if finding.root_cause.is_empty() {
        finding.root_cause.push_str("не видно из дайджеста");
    }
    finding.title = truncate_chars(&finding.title, TITLE_CHARS);
    finding.artifacts = normalize_artifacts(finding.artifacts);
    Some(finding)
}

/// Trims every text field in place.
fn trim_fields(finding: &mut Finding) {
    finding.title = finding.title.trim().to_owned();
    finding.symptom = finding.symptom.trim().to_owned();
    finding.severity = finding.severity.trim().to_ascii_lowercase();
    finding.fingerprint_hint = finding.fingerprint_hint.trim().to_owned();
    finding.evidence = finding.evidence.trim().to_owned();
    finding.root_cause = finding.root_cause.trim().to_owned();
    finding.fix = finding.fix.trim().to_owned();
    finding.tests = finding.tests.trim().to_owned();
    finding.acceptance = finding.acceptance.trim().to_owned();
}

/// Reports whether title, symptom, and severity survived validation.
fn has_required_fields(finding: &Finding) -> bool {
    if finding.title.is_empty() || finding.symptom.is_empty() {
        tracing::warn!("chat audit finding skipped: empty title or symptom");
        return false;
    }
    if !matches!(finding.severity.as_str(), "p0" | "p1" | "p2") {
        tracing::warn!(severity = %finding.severity, "chat audit finding skipped: severity");
        return false;
    }
    true
}

/// Reports whether the repair, test, and acceptance sections are present.
const fn has_sections(finding: &Finding) -> bool {
    !finding.fix.is_empty() && !finding.tests.is_empty() && !finding.acceptance.is_empty()
}

/// Trims artifacts, drops empty ones, and caps their length.
fn normalize_artifacts(artifacts: Vec<String>) -> Vec<String> {
    artifacts
        .into_iter()
        .map(|artifact| artifact.trim().to_owned())
        .filter(|artifact| !artifact.is_empty())
        .map(|artifact| truncate_chars(&artifact, ARTIFACT_CHARS))
        .collect()
}
