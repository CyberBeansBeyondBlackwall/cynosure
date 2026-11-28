//! OpenAI-compatible Chat Completions adapter for the shared `Think` trait.

mod agent;
mod audit;
mod chatgpt;
mod model;
mod observed;
mod openrouter;
mod provider;
mod tools;

pub use agent::MemoryThink;
pub use chatgpt::{ChatGptThink, chatgpt_login};
pub use model::{
    ModelContext, ModelStep, Step, StepFuture, ToolCall, ToolMode, ToolResult, ToolTurn,
};
pub use observed::{
    Evidence, FinalRejection, FindOpenMailDecisions, MailDecisionFuture, MailDecisionPage,
    MailDecisionQuery, ObservedIssue, ObservedOptions, ObservedResult, OpenMailDecision,
    PriorMailEvidence, ResearchStage, ToolEvidence, TurnMetrics,
};
pub use openrouter::{OpenRouterKeyUsage, ProviderUsage};
pub use provider::ConfiguredThink;

pub use tools::{Attribute, FieldMatch, MemoryTool, SlotMatch};

mod schema;
mod sse;
mod transport;
mod wire;

use cynosure_contract::{
    ContractFuture,
    channel::InvocationRef,
    think::{Effort, Think, ThinkRequest},
    types::Value,
};
use reqwest::{Url, header::HeaderValue};

/// Errors deliberately omit host configuration, request contents, provider
/// text, and upstream error sources. HTTP failures report only the status.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ThinkError {
    #[error("missing or invalid host configuration: {0}")]
    Configuration(&'static str),
    #[error("failed to initialize model HTTP client")]
    ClientBuild,
    #[error("ChatGPT sign-in required; run cynosure-chatgpt-login")]
    AuthRequired,
    #[error(
        "ChatGPT credentials could not be safely stored or read (requires a private Unix application data directory outside Git checkouts)"
    )]
    AuthStore,
    #[error("ChatGPT credentials are being updated by another login or refresh")]
    AuthBusy,
    #[error("invalid ChatGPT credentials or token reply")]
    AuthData,
    #[error("ChatGPT token exchange returned HTTP {0}")]
    AuthStatus(u16),
    #[error("ChatGPT authorization failed")]
    AuthLogin,
    #[error("cannot bind ChatGPT redirect listener at 127.0.0.1:1455")]
    AuthCallbackBind,
    #[error("ChatGPT authorization callback timed out")]
    AuthCallbackTimeout,
    #[error("model call timed out")]
    Timeout,
    #[error("model HTTP request or response read failed")]
    Transport,
    #[error("model endpoint returned HTTP {0}")]
    HttpStatus(u16),
    #[error("response type is not supported by this model adapter")]
    UnsupportedSchema,
    #[error("resolved inputs do not match the declared ports")]
    InvalidInputs,
    #[error("model endpoint returned an error in a successful HTTP response")]
    ProviderError,
    #[error("model refused the request")]
    Refused,
    #[error("model response did not complete normally")]
    Incomplete,
    #[error("model response exceeded the size limit")]
    ResponseTooLarge,
    #[error("invalid model response format")]
    InvalidResponse,
    #[error("model output did not match the response schema")]
    SchemaMismatch,
    /// The pointer contains declared field names or positions, never the value.
    #[error("model output at {pointer:?} expected {expected}")]
    SchemaMismatchAt {
        pointer: String,
        expected: &'static str,
    },
    #[error("typed answer rejected by host validation")]
    FinalRejected,
    #[error("invalid memory tool call")]
    InvalidToolCall,
    #[error("hourly model call limit reached")]
    HourlyLimit,
    #[error("invalid model step budget")]
    InvalidStepBudget,
    #[error("model requested tools on the final step")]
    StepLimit,
    #[error("memory read failed")]
    MemoryRead,
    #[error("memory tool result exceeded the size limit")]
    MemoryResultTooLarge,
    #[error("tool audit operation failed")]
    Audit,
    #[error("memory tool worker stopped")]
    ToolWorker,
    #[error("could not read or write the private model recording")]
    Recording,
    #[error("model replay has no recorded response for this request")]
    ReplayMiss,
}

impl ThinkError {
    pub fn is_schema_mismatch(&self) -> bool {
        matches!(self, Self::SchemaMismatch | Self::SchemaMismatchAt { .. })
    }

    /// Content-free diagnostic code. Never include upstream text in this mapping.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Configuration(_) => "configuration",
            Self::ClientBuild => "client_build",
            Self::AuthRequired => "auth_required",
            Self::AuthStore => "auth_store",
            Self::AuthBusy => "auth_busy",
            Self::AuthData => "auth_data",
            Self::AuthStatus(_) => "auth_status",
            Self::AuthLogin => "auth_login",
            Self::AuthCallbackBind => "auth_callback_bind",
            Self::AuthCallbackTimeout => "auth_callback_timeout",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::HttpStatus(_) => "http_status",
            Self::UnsupportedSchema => "unsupported_schema",
            Self::InvalidInputs => "invalid_inputs",
            Self::ProviderError => "provider_error",
            Self::Refused => "refused",
            Self::Incomplete => "incomplete",
            Self::ResponseTooLarge => "response_too_large",
            Self::InvalidResponse => "invalid_response",
            Self::SchemaMismatch | Self::SchemaMismatchAt { .. } => "schema_mismatch",
            Self::FinalRejected => "final_rejected",
            Self::InvalidToolCall => "invalid_tool_call",
            Self::InvalidStepBudget => "invalid_step_budget",
            Self::HourlyLimit => "hourly_limit",
            Self::StepLimit => "step_limit",
            Self::MemoryRead => "memory_read",
            Self::MemoryResultTooLarge => "memory_result_too_large",
            Self::Audit => "audit",
            Self::ToolWorker => "tool_worker",
            Self::Recording => "recording",
            Self::ReplayMiss => "replay_miss",
        }
    }
}

/// Host policy for each actual provider request, including tool turns.
pub trait CallObserver: Send + Sync {
    fn start(&self, invocation: &InvocationRef, model: &str) -> Result<i64, ThinkError>;
    fn finish(&self, call: i64, usage: ProviderUsage) -> Result<(), ThinkError>;
}

/// Reusable provider adapter. Construct only from trusted host configuration,
/// never from fields in a flow or model reply.
#[derive(Clone)]
pub struct OpenAiThink {
    http: reqwest::Client,
    endpoint: Url,
    authorization: Option<HeaderValue>,
    model: String,
    reasoning_effort: Option<Effort>,
    observer: Option<std::sync::Arc<dyn CallObserver>>,
}

impl OpenAiThink {
    /// Reads `CYNOSURE_LLM_BASE_URL`, `CYNOSURE_LLM_MODEL`, and optionally
    /// `CYNOSURE_LLM_API_KEY`. Does not load dotenv files or contact the provider.
    pub fn from_env() -> Result<Self, ThinkError> {
        const URL: &str = "CYNOSURE_LLM_BASE_URL";
        const MODEL: &str = "CYNOSURE_LLM_MODEL";
        const KEY: &str = "CYNOSURE_LLM_API_KEY";
        let read = |name| std::env::var(name).map_err(|_| ThinkError::Configuration(name));
        let url = read(URL)?;
        let model = read(MODEL)?;
        let key = match std::env::var(KEY) {
            Ok(key) => Some(key),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => return Err(ThinkError::Configuration(KEY)),
        };
        Self::new(&url, &model, key.as_deref())
    }

    /// `base_url` is the API root (e.g. `https://example.invalid/v1`), not
    /// the full Chat Completions URL. `None` omits authorization.
    pub fn new(base_url: &str, model: &str, api_key: Option<&str>) -> Result<Self, ThinkError> {
        let endpoint = transport::endpoint(base_url)?;
        if model.trim().is_empty() {
            return Err(ThinkError::Configuration("CYNOSURE_LLM_MODEL"));
        }
        let authorization = api_key.map(transport::bearer).transpose()?;
        Ok(Self {
            http: transport::client()?,
            endpoint,
            authorization,
            model: model.to_owned(),
            reasoning_effort: None,
            observer: None,
        })
    }

    pub fn with_reasoning_effort(mut self, effort: Effort) -> Self {
        self.reasoning_effort = Some(effort);
        self
    }

    pub fn with_observer(mut self, observer: std::sync::Arc<dyn CallObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    async fn complete(&self, request: ThinkRequest) -> Result<Value, ThinkError> {
        let body = wire::request(&self.model, &request)?;
        let (sse, body) = self.send(&request.invocation, body).await?;
        let content = wire::content(sse, &body)?;
        schema::decode(&request.spec.response, &content)
    }

    async fn send(
        &self,
        invocation: &InvocationRef,
        mut body: serde_json::Value,
    ) -> Result<(bool, Vec<u8>), ThinkError> {
        if let Some(effort) = self.reasoning_effort {
            body["reasoning"] = serde_json::json!({"effort": effort.as_str()});
        }
        let call = if let Some(observer) = &self.observer {
            // Complete JSON replies carry OpenRouter's billed usage in one place.
            body["stream"] = serde_json::json!(false);
            Some((observer, observer.start(invocation, &self.model)?))
        } else {
            None
        };
        let mut post = self.http.post(self.endpoint.clone()).json(&body);
        if let Some(auth) = &self.authorization {
            post = post.header(reqwest::header::AUTHORIZATION, auth.clone());
        }
        let response = transport::read(post).await?;
        if let Some((observer, call)) = call {
            observer.finish(call, ProviderUsage::from_json(&response.1))?;
        }
        Ok(response)
    }
}

impl Think for OpenAiThink {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move { Ok(self.complete(request).await?) })
    }
}

impl ModelStep for OpenAiThink {
    fn step<'a>(
        &'a self,
        request: &'a ThinkRequest,
        history: &'a [ToolTurn],
        mode: ToolMode,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            self.step_with_context(request, history, mode, &mut ModelContext::default())
                .await
        })
    }

    fn step_with_context<'a>(
        &'a self,
        request: &'a ThinkRequest,
        history: &'a [ToolTurn],
        mode: ToolMode,
        context: &'a mut ModelContext,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            let body = wire::step_request(
                &self.model,
                request,
                history,
                mode,
                (context.mail, context.history),
                mode == ToolMode::Allow,
            )?;
            let (sse, body) = self.send(&request.invocation, body).await?;
            if sse {
                return Err(ThinkError::InvalidResponse);
            }
            wire::step_reply(&request.spec.response, &body, context)
        })
    }
}
