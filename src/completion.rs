use crate::{Effort, ToolMode, Usage, Value};

/// One successful completion response: the assistant message plus the usage
/// block the provider billed for it.
pub(crate) struct Completion {
    /// The assistant message the provider returned.
    pub message: Value,
    /// Token usage the provider reported, when it reported any.
    pub usage: Option<Usage>,
    /// Provider `finish_reason` for this completion, when it returned one.
    pub finish_reason: Option<String>,
}

/// The title generator's output; usage survives even when the reply is empty,
/// because the request was still billed.
pub(crate) struct TitleResult {
    /// The generated title, or the generator's failure reason.
    pub title: Result<String, String>,
    /// Token usage the provider reported, when it reported any.
    pub usage: Option<Usage>,
}

/// Everything that shapes one completion request.
#[derive(Clone, Copy)]
pub(crate) struct CompletionRequest<'messages> {
    /// The conversation sent to the model.
    pub messages: &'messages [Value],
    /// Cap on generated tokens for this request.
    pub max_tokens: u32,
    /// Whether this request is the final tool-free synthesis.
    pub synthesis: bool,
    /// Whether the provider runs its reasoning phase.
    pub reasoning: bool,
    /// Tier the turn classifier resolved (`llm.reasoning_effort = "auto"`);
    /// ignored for a fixed mode, where the configured value wins.
    pub effort: Option<Effort>,
    /// Sampling temperature for the request.
    pub temperature: f64,
    /// Tool and addressing capabilities for this request.
    pub tools: ToolMode,
}

impl<'messages> CompletionRequest<'messages> {
    /// A request for `messages`, addressed to `owner`, capped at `max_tokens`.
    pub(crate) const fn new(messages: &'messages [Value], owner: bool, max_tokens: u32) -> Self {
        Self {
            messages,
            max_tokens,
            synthesis: false,
            reasoning: true,
            effort: None,
            temperature: 0.7,
            tools: ToolMode {
                owner,
                feature_tools: false,
                research_mode: false,
                allow_sticker: false,
                allow_feature: false,
                scheduled_run: false,
                python: false,
            },
        }
    }

    /// Marks the request as the final tool-free synthesis.
    pub(crate) const fn synthesis(mut self, enabled: bool) -> Self {
        self.synthesis = enabled;
        self
    }

    /// Disables the provider's reasoning phase.
    pub(crate) const fn without_reasoning(mut self) -> Self {
        self.reasoning = false;
        self
    }

    /// Pins the reasoning effort tier.
    pub(crate) const fn effort(mut self, effort: Effort) -> Self {
        self.effort = Some(effort);
        self
    }

    /// The tool capabilities resolved from the request.
    pub(crate) const fn tool_mode(&self) -> ToolMode {
        self.tools
    }

    /// Enables proposal-gated feature tools.
    pub(crate) const fn feature_tools(mut self, enabled: bool) -> Self {
        self.tools.feature_tools = enabled;
        self
    }

    /// Enables the multi-source research mode.
    pub(crate) const fn research_mode(mut self, enabled: bool) -> Self {
        self.tools.research_mode = enabled;
        self
    }

    /// Allows sticker delivery for this turn.
    pub(crate) const fn allow_sticker(mut self, enabled: bool) -> Self {
        self.tools.allow_sticker = enabled;
        self
    }

    /// Allows the feature-request path for this turn.
    pub(crate) const fn allow_feature(mut self, enabled: bool) -> Self {
        self.tools.allow_feature = enabled;
        self
    }

    /// Marks an unattended scheduled run; interactive-only task mutations stay hidden.
    pub(crate) const fn scheduled_run(mut self, enabled: bool) -> Self {
        self.tools.scheduled_run = enabled;
        self
    }

    /// Exposes the python sandbox tool when the operator enabled it.
    pub(crate) const fn python_enabled(mut self, enabled: bool) -> Self {
        self.tools.python = enabled;
        self
    }
}

/// Why a completion attempt failed.
#[derive(Debug)]
pub(crate) enum CompleteError {
    /// The provider rejected the request.
    Rejected,
    /// The attempt ran past its deadline.
    Timeout,
    /// The provider answered with a non-success HTTP status.
    Status(u16),
    /// The request failed for an unclassified reason.
    Failed,
}

impl CompleteError {
    /// Stable log label for the failure.
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::Timeout => "timeout".into(),
            Self::Status(code) => format!("http_{code}"),
            Self::Rejected => "rejected".into(),
            Self::Failed => "model".into(),
        }
    }
}
