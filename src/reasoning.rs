use crate::jev::{ChoiceQuestion, JevClient};
use crate::prelude::*;
use crate::{LlmSettings, ReasoningSettings, clamp_state, is_stop_turn};

/// Resolved `reasoning_effort` tier. Ordered from cheapest to most expensive so
/// `min` implements the configured ceiling and `max` the omp-style floor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Effort {
    /// Reasoning is not requested.
    None,
    /// One obvious answer or action.
    Low,
    /// A few candidates or one small trap.
    Medium,
    /// Several competing explanations or designs.
    High,
}

impl Effort {
    /// Parses a configured tier name case-insensitively.
    pub(crate) fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "none" => Self::None,
            "low" => Self::Low,
            "medium" => Self::Medium,
            "high" => Self::High,
            _ => return None,
        })
    }

    /// Returns the wire name sent to the provider.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// How `llm.reasoning_effort` reaches the request body. `Auto` asks the tiny
/// classifier per turn; the literal `auto` is never sent to the provider.
#[derive(Clone, Debug)]
pub(crate) enum ReasoningMode {
    /// Reasoning is not requested.
    Off,
    /// The literal effort value sent to the provider.
    Fixed(String),
    /// The tier is classified per turn within this policy.
    Auto(ReasoningPolicy),
}

impl ReasoningMode {
    /// Reads `llm.reasoning_effort`, treating blanks and `none` as off.
    pub(crate) fn from_settings(settings: &LlmSettings) -> Self {
        let raw = settings
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .unwrap_or_default();
        if raw.is_empty() || raw.eq_ignore_ascii_case("none") {
            Self::Off
        } else if raw.eq_ignore_ascii_case("auto") {
            Self::Auto(ReasoningPolicy::from_settings(&settings.reasoning))
        } else {
            Self::Fixed(raw.to_owned())
        }
    }

    /// Whether any reasoning effort is requested.
    pub(crate) const fn is_configured(&self) -> bool {
        !matches!(self, Self::Off)
    }

    /// The `auto` policy, when the mode classifies per turn.
    pub(crate) const fn policy(&self) -> Option<&ReasoningPolicy> {
        match self {
            Self::Auto(policy) => Some(policy),
            Self::Off | Self::Fixed(_) => None,
        }
    }
}

/// The ceiling and the fallback tier of the `auto` mode, parsed once at
/// startup. `validate` rejects unknown tier names, so parse fallbacks here only
/// cover a hand-built config.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReasoningPolicy {
    /// Tier used when classification is unavailable.
    pub default: Effort,
    /// Ceiling the classified tier is clamped to.
    pub max: Effort,
}

impl ReasoningPolicy {
    /// Parses both tiers, falling back to `low` and `high`.
    pub(crate) fn from_settings(settings: &ReasoningSettings) -> Self {
        let tier = |value: &str, fallback: Effort| Effort::parse(value).unwrap_or(fallback);
        Self {
            default: tier(&settings.default, Effort::Low),
            max: tier(&settings.max, Effort::High),
        }
    }

    /// The classified tier, clamped the way omp clamps `auto`: never below
    /// `low` (a turn that asks for reasoning asks for at least some), never
    /// above the configured ceiling.
    pub(crate) fn resolve(self, classified: Option<Effort>) -> Effort {
        classified
            .unwrap_or(self.default)
            .max(Effort::Low)
            .min(self.max)
    }
}

/// The per-turn `auto` classifier, shared through `Arc` so a turn can start it
/// before the model slot is taken without cloning the whole `ChatConfig`.
#[derive(Clone)]
pub(crate) struct ReasoningJudge {
    /// The configured mode this judge serves.
    pub mode: ReasoningMode,
    /// The tiny-model client, when classification is enabled.
    pub classifier: Option<JevClient>,
    /// Concurrency limit shared by in-flight classifications.
    pub slots: Option<Arc<Semaphore>>,
}

impl ReasoningJudge {
    /// Builds the `auto` classifier once at startup.
    ///
    /// A missing `JEV_API_KEY`
    /// disables classification loudly and leaves the policy default in place, so
    /// a chat turn never depends on the tiny model being reachable; a malformed
    /// `[llm.reasoning]` section already fails startup validation.
    pub(crate) fn from_settings(settings: &LlmSettings) -> Self {
        let mode = ReasoningMode::from_settings(settings);
        let (classifier, slots) = Self::classifier(settings, &mode);
        Self {
            mode,
            classifier,
            slots,
        }
    }

    /// Builds the classifier client and its shared concurrency limit.
    ///
    /// Both stay `None` when the mode is not `auto`, the key is missing, or the
    /// endpoint cannot be parsed, so classification simply falls back.
    fn classifier(
        settings: &LlmSettings,
        mode: &ReasoningMode,
    ) -> (Option<JevClient>, Option<Arc<Semaphore>>) {
        if mode.policy().is_none() {
            return (None, None);
        }
        let key = env::var("JEV_API_KEY")
            .ok()
            .filter(|value| !value.trim().is_empty());
        let Some(api_key) = key else {
            tracing::warn!(
                "llm.reasoning_effort = auto without JEV_API_KEY: using the fallback tier"
            );
            return (None, None);
        };
        let url = match crate::parse_http_endpoint(&settings.reasoning.url, "llm.reasoning.url") {
            Ok(url) => url,
            Err(error) => {
                tracing::warn!(%error, "reasoning classifier disabled");
                return (None, None);
            }
        };
        let policy = &settings.reasoning;
        match JevClient::new(
            url,
            api_key,
            policy.model.clone(),
            Duration::from_millis(policy.timeout_ms),
            policy.max_response_bytes,
        ) {
            Ok(client) => (
                Some(client),
                Some(Arc::new(Semaphore::new(policy.concurrency))),
            ),
            Err(error) => {
                tracing::warn!(%error, "reasoning classifier disabled");
                (None, None)
            }
        }
    }

    /// Whether a classification could actually change this turn's tier.
    ///
    /// A fixed
    /// or disabled mode, a missing key and a pinned ceiling cannot; neither can
    /// a turn that never reaches the model: a suppressed stop-phrase, a vision
    /// turn, a blank prompt or a sticker turn, which answers in one round.
    pub(crate) fn wants(
        &self,
        prompt: &str,
        followup: bool,
        has_media: bool,
        sticker: bool,
    ) -> bool {
        self.can_classify()
            && !has_media
            && !sticker
            && !is_stop_turn(prompt, followup)
            && !prompt.trim().is_empty()
    }

    /// True when a classification could actually change the tier: a fixed or
    /// disabled mode, a missing key and a pinned ceiling all resolve to the same
    /// tier without a request.
    pub(crate) fn can_classify(&self) -> bool {
        self.classifier.is_some()
            && self
                .mode
                .policy()
                .is_some_and(|policy| policy.max > Effort::Low)
    }

    /// Resolves the tier for one turn from the bounded state built by
    /// `judge_state`, so the spawned task owns only the truncated copy.
    ///
    /// `None` means "not in auto mode"; a classifier failure or a busy slot
    /// falls back to the policy default and never fails the turn.
    pub(crate) async fn resolve(&self, prompt: &str) -> Option<Effort> {
        let policy = self.mode.policy()?;
        let Some(classifier) = &self.classifier else {
            return Some(policy.resolve(None));
        };
        // A ceiling at or below `low` pins every answer, so the request would
        // be pure cost.
        if policy.max <= Effort::Low {
            return Some(policy.resolve(None));
        }
        let min_confidence = config().llm.reasoning.min_confidence;
        let observed = match &self.slots {
            Some(slots) => match Arc::clone(slots).try_acquire_owned() {
                Ok(_permit) => classify(classifier, prompt, min_confidence).await,
                Err(_) => None,
            },
            None => classify(classifier, prompt, min_confidence).await,
        };
        Some(policy.resolve(observed))
    }
}

/// The classifier's rubric: how much independent reasoning the answer needs,
/// ported from omp's `auto-thinking` question. Volume of work, politeness and
/// verbosity are explicitly not signals.
pub(crate) const EFFORT_INSTRUCTIONS: &str = "The state is one message a person sent to a chat bot. Judge how much independent reasoning the answer needs: whether the answer, fix, or design is given, or which explanation, design, or diagnosis remains open. Judge inherent difficulty, not politeness, tone, or verbosity. The volume of work never raises it. If torn between two levels, choose the lower one.";

/// The per-tier rubric lines handed to the classifier.
pub(crate) const EFFORT_CRITERIA: &[(&str, &str)] = &[
    (
        "low",
        "One obvious answer or action: small talk, a definition, a translation, a count, a lookup, a short opinion.",
    ),
    (
        "medium",
        "A few candidates in one place, or one small trap: choosing between options, a short comparison, a small calculation, advice with tradeoffs.",
    ),
    (
        "high",
        "Several competing explanations or designs: architecture, debugging an unclear cause, proving a claim, a long multi-source analysis, a plan whose steps are not given.",
    ),
];

/// The classifier's question name inside the `answers` object.
pub(crate) const EFFORT_QUESTION: &str = "effort";

/// The bounded state the judge classifies.
///
/// The prompt plus the message it replies to, because a two-word "почему?" only
/// carries its difficulty with that context. Mirrors the reply-context line of
/// `router_gate::jev_state`.
pub(crate) fn judge_state(prompt: &str, reply_context: Option<&str>) -> String {
    let mut state = clamp_state(prompt);
    if let Some(context) = reply_context {
        state.push_str("\nконтекст ответа: ");
        state.push_str(&clamp_state(context));
    }
    state
}

/// One bounded classification request against the configured tiny model.
/// `prompt` is bounded by `clamp_state` before it reaches this call.
pub(crate) async fn classify(
    classifier: &JevClient,
    prompt: &str,
    min_confidence: f64,
) -> Option<Effort> {
    classifier
        .ask(
            prompt,
            ChoiceQuestion {
                name: EFFORT_QUESTION,
                instructions: EFFORT_INSTRUCTIONS,
                criteria: EFFORT_CRITERIA,
            },
            min_confidence,
        )
        .await
        .and_then(|choice| {
            Effort::parse(&choice).or_else(|| {
                tracing::warn!(
                    question = EFFORT_QUESTION,
                    "effort classifier returned an unknown tier"
                );
                None
            })
        })
}
