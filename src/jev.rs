use crate::elapsed_ms;
use crate::prelude::*;
use crate::router::Decision;
use crate::sanitize_text;

/// One `choice` question of the `TypeSafe System One` (`Jev`) API.
pub(crate) struct ChoiceQuestion<'input> {
    /// Question name sent as the key under `questions`.
    pub name: &'input str,
    /// Task instruction shown to the model.
    pub instructions: &'input str,
    /// Named answers and the criteria that distinguish them.
    pub criteria: &'input [(&'input str, &'input str)],
}

/// The router's four-answer question. The reasoning classifier builds its own.
const ACTION: ChoiceQuestion<'static> = ChoiceQuestion {
    name: "action",
    instructions: crate::JEV_INSTRUCTIONS_PROMPT,
    criteria: &[
        ("reply", crate::JEV_REPLY_PROMPT),
        ("sticker", crate::JEV_STICKER_PROMPT),
        ("wait", crate::JEV_WAIT_PROMPT),
        ("silent", crate::JEV_SILENT_PROMPT),
    ],
};

/// Client for the `TypeSafe System One` (`Jev`) decisions API.
///
/// Any failure — transport, status, size, JSON shape, low confidence — returns
/// `None`, and the caller falls back to its deterministic table or default tier.
#[derive(Clone)]
pub(crate) struct JevClient {
    /// HTTP client with redirects disabled.
    http: reqwest::Client,
    /// Decisions endpoint.
    url: Url,
    /// Bearer token for the endpoint.
    api_key: String,
    /// Model name sent in every request.
    model: String,
    /// Hard cap on the response body size.
    max_response_bytes: usize,
}

impl JevClient {
    /// Builds a client whose requests never follow redirects.
    ///
    /// # Errors
    ///
    /// Returns a message when the HTTP client cannot be built.
    pub(crate) fn new(
        url: Url,
        api_key: String,
        model: String,
        timeout: Duration,
        max_response_bytes: usize,
    ) -> Result<Self, String> {
        // The endpoint is fixed by configuration; a redirect must never turn
        // it into a request to an unexpected host carrying the API key.
        let telegram = &config().telegram;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(telegram.connect_timeout_secs))
            .timeout(timeout)
            .pool_idle_timeout(Duration::from_secs(telegram.pool_idle_timeout_secs))
            .tcp_keepalive(Duration::from_secs(telegram.tcp_keepalive_secs))
            .tcp_nodelay(true)
            .redirect(Policy::none())
            .build()
            .map_err(|error| format!("unable to build the jev HTTP client: {error}"))?;
        Ok(Self {
            http,
            url,
            api_key,
            model,
            max_response_bytes,
        })
    }

    /// Asks one question and returns the chosen label once it clears
    /// `min_confidence`.
    ///
    /// The body shape and the confidence ladder are shared by
    /// every caller so the router and the reasoning judge cannot drift; the
    /// threshold is per call because the router applies it per chat.
    pub(crate) async fn ask(
        &self,
        state: &str,
        question: ChoiceQuestion<'_>,
        min_confidence: f64,
    ) -> Option<String> {
        let started = time::Instant::now();
        let body = ask_body(&self.model, state, &question);
        let response = self.post(&body, question.name, started).await?;
        let bytes = self.read_body(response, question.name).await?;
        parse_answer(&bytes, question.name, min_confidence, started)
    }

    /// Sends the question body, rejecting transport, status, and size failures.
    async fn post(
        &self,
        body: &Value,
        name: &str,
        started: time::Instant,
    ) -> Option<reqwest::Response> {
        let response = match self
            .http
            .post(self.url.clone())
            .bearer_auth(&self.api_key)
            .header("content-type", "application/json")
            .json(body)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                tracing::warn!(
                    host = self.url.host_str(),
                    question = name,
                    elapsed_ms = elapsed_ms(started),
                    error = %error,
                    "jev request failed"
                );
                return None;
            }
        };
        if !response.status().is_success() {
            tracing::warn!(
                status = response.status().as_u16(),
                question = name,
                elapsed_ms = elapsed_ms(started),
                "jev HTTP error"
            );
            return None;
        }
        if response.content_length().is_some_and(|length| {
            usize::try_from(length)
                .ok()
                .is_none_or(|bytes| bytes > self.max_response_bytes)
        }) {
            tracing::warn!(
                question = name,
                max = self.max_response_bytes,
                "jev response too large"
            );
            return None;
        }
        Some(response)
    }

    /// Reads the body while enforcing the cap on decoded chunks too.
    async fn read_body(&self, response: reqwest::Response, name: &str) -> Option<Vec<u8>> {
        let mut stream = response;
        let mut bytes = Vec::new();
        loop {
            let next = match stream.chunk().await {
                Ok(next) => next,
                Err(error) => {
                    tracing::warn!(question = name, %error, "jev response read failed");
                    return None;
                }
            };
            let Some(chunk) = next else {
                break;
            };
            if bytes.len().saturating_add(chunk.len()) > self.max_response_bytes {
                tracing::warn!(
                    question = name,
                    max = self.max_response_bytes,
                    "jev response too large"
                );
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        Some(bytes)
    }

    /// The router's `reply` / `sticker` / `wait` / `silent` decision.
    pub(crate) async fn decide(&self, state: &str, min_confidence: f64) -> Option<Decision> {
        let choice = self.ask(state, ACTION, min_confidence).await?;
        let decision = match choice.as_str() {
            "reply" => Decision::Reply,
            "sticker" => Decision::Sticker,
            "wait" => Decision::Wait,
            "silent" => Decision::Silent,
            _ => {
                tracing::warn!(
                    question = ACTION.name,
                    "jev returned an unknown action choice"
                );
                tracing::trace!(choice = %sanitize_text(&choice), "jev raw choice");
                return None;
            }
        };
        tracing::debug!(decision = ?decision, "jev decision");
        Some(decision)
    }
}

/// Builds the JSON body for one `choice` question.
fn ask_body(model: &str, state: &str, question: &ChoiceQuestion<'_>) -> Value {
    let criteria: serde_json::Map<String, Value> = question
        .criteria
        .iter()
        .map(|(name, description)| ((*name).to_owned(), Value::String((*description).to_owned())))
        .collect();
    serde_json::json!({
        "model": model,
        "state": state,
        "questions": {
            question.name: {
                "type": "choice",
                "instructions": question.instructions,
                "criteria": criteria
            }
        }
    })
}

/// Parses the answer and applies the confidence ladder.
fn parse_answer(
    bytes: &[u8],
    name: &str,
    min_confidence: f64,
    started: time::Instant,
) -> Option<String> {
    let value = parse_answer_json(bytes, name)?;
    let pointer = format!("/answers/{name}");
    let answer = answer_value(&value, &pointer, name)?;
    let choice = answer_choice(answer, name)?;
    let confidence = answer_confidence(answer, choice, name)?;
    if !confidence.is_finite() || confidence < min_confidence {
        tracing::debug!(
            question = name,
            confidence,
            min = min_confidence,
            elapsed_ms = elapsed_ms(started),
            "jev confidence too low"
        );
        return None;
    }
    tracing::debug!(
        question = name,
        choice_len = choice.chars().count(),
        confidence,
        elapsed_ms = elapsed_ms(started),
        "jev answer"
    );
    Some(choice.to_owned())
}

/// Parses the response body as JSON, logging the failure with its question.
fn parse_answer_json(bytes: &[u8], name: &str) -> Option<Value> {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        tracing::warn!(
            question = name,
            bytes = bytes.len(),
            "jev response is not JSON"
        );
        return None;
    };
    Some(value)
}

/// Reads one question answer from the parsed body.
fn answer_value<'value>(value: &'value Value, pointer: &str, name: &str) -> Option<&'value Value> {
    let Some(answer) = value.pointer(pointer) else {
        tracing::warn!(question = name, "jev response missing answer");
        return None;
    };
    Some(answer)
}

/// Reads the chosen label from one answer.
fn answer_choice<'answer>(answer: &'answer Value, name: &str) -> Option<&'answer str> {
    let Some(choice) = answer.get("choice").and_then(Value::as_str) else {
        tracing::warn!(question = name, "jev response missing choice");
        return None;
    };
    Some(choice)
}

/// Reads the answer confidence, falling back to the single-choice form.
fn answer_confidence(answer: &Value, choice: &str, name: &str) -> Option<f64> {
    let Some(confidence) = answer
        .get("probabilities")
        .and_then(|probabilities| probabilities.get(choice))
        .and_then(Value::as_f64)
        .or_else(|| answer.get("confidence").and_then(Value::as_f64))
    else {
        tracing::warn!(question = name, "jev response missing confidence");
        return None;
    };
    Some(confidence)
}
