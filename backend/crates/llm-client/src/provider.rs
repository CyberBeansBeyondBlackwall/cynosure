use cynosure_contract::{
    ContractFuture,
    think::{Metered, Think, ThinkRequest},
    types::Value,
};

use crate::{
    ChatGptThink, ModelContext, ModelStep, OpenAiThink, StepFuture, ThinkError, ToolMode, ToolTurn,
};

/// A provider selected by trusted host configuration. Never construct from
/// flow definitions, user requests, or model output.
pub enum ConfiguredThink {
    OpenAi(OpenAiThink),
    ChatGpt(ChatGptThink),
}

impl ConfiguredThink {
    /// Reads `CYNOSURE_LLM_PROVIDER` (`openai`, the default, or `chatgpt`).
    /// Both read `CYNOSURE_LLM_MODEL`; only `openai` reads the API URL/key.
    pub fn from_env() -> Result<Self, ThinkError> {
        const PROVIDER: &str = "CYNOSURE_LLM_PROVIDER";
        match std::env::var(PROVIDER).as_deref() {
            Err(std::env::VarError::NotPresent) | Ok("openai") => {
                if std::env::var_os("CYNOSURE_MODEL_RECORD").is_some()
                    || std::env::var_os("CYNOSURE_MODEL_REPLAY").is_some()
                {
                    return Err(ThinkError::Configuration(
                        "record and replay modes require the ChatGPT adapter",
                    ));
                }
                OpenAiThink::from_env().map(Self::OpenAi)
            }
            Ok("chatgpt") => ChatGptThink::from_env().map(Self::ChatGpt),
            _ => Err(ThinkError::Configuration(PROVIDER)),
        }
    }
}

impl Think for ConfiguredThink {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        match self {
            Self::OpenAi(model) => model.think(request),
            Self::ChatGpt(model) => model.think(request),
        }
    }

    fn think_metered(&self, request: ThinkRequest) -> ContractFuture<'_, Metered> {
        match self {
            Self::OpenAi(model) => model.think_metered(request),
            Self::ChatGpt(model) => model.think_metered(request),
        }
    }
}

impl ModelStep for ConfiguredThink {
    fn step<'a>(
        &'a self,
        request: &'a ThinkRequest,
        history: &'a [ToolTurn],
        mode: ToolMode,
    ) -> StepFuture<'a> {
        match self {
            Self::OpenAi(model) => model.step(request, history, mode),
            Self::ChatGpt(model) => model.step(request, history, mode),
        }
    }

    fn step_with_context<'a>(
        &'a self,
        request: &'a ThinkRequest,
        history: &'a [ToolTurn],
        mode: ToolMode,
        context: &'a mut ModelContext,
    ) -> StepFuture<'a> {
        match self {
            Self::OpenAi(model) => model.step_with_context(request, history, mode, context),
            Self::ChatGpt(model) => model.step_with_context(request, history, mode, context),
        }
    }
}
