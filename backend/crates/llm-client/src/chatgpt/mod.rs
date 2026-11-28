mod auth;
mod recording;
mod responses;
mod store;

pub use auth::chatgpt_login;

use cynosure_contract::{
    ContractFuture,
    think::{Metered, Think, ThinkRequest, ThinkUsage},
    types::Value,
};
use serde_json::Value as Json;
use tokio::sync::Mutex;

use self::{auth::Tokens, store::Store};
use crate::{ModelContext, ModelStep, Step, StepFuture, ThinkError, ToolMode, ToolTurn, transport};

const RESPONSES_URL: &str = "https://chatgpt.com/backend-api/codex/responses";

/// ChatGPT subscription-backed Responses adapter for local development.
/// Credentials are loaded per call from the same app data store as login.
/// Subscription credentials never go to a caller-selected endpoint.
pub struct ChatGptThink {
    model: String,
    reasoning_effort: Option<&'static str>,
    transport: Transport,
}

enum Transport {
    Live(Box<Live>, Option<recording::Writer>),
    Replay(recording::Replay),
}

struct Live {
    http: reqwest::Client,
    store: Store,
    refresh: Mutex<()>,
    responses_url: String,
    token_url: String,
}

impl ChatGptThink {
    /// Reads model and optional reasoning effort; no network or token lookup.
    pub fn from_env() -> Result<Self, ThinkError> {
        const MODEL: &str = "CYNOSURE_LLM_MODEL";
        const EFFORT: &str = "CYNOSURE_LLM_REASONING_EFFORT";
        let reasoning_effort = match std::env::var(EFFORT).as_deref() {
            Err(std::env::VarError::NotPresent) => None,
            Ok("medium") => Some("medium"),
            _ => return Err(ThinkError::Configuration(EFFORT)),
        };
        let mut client =
            Self::new(&std::env::var(MODEL).map_err(|_| ThinkError::Configuration(MODEL))?)?;
        client.reasoning_effort = reasoning_effort;
        Ok(client)
    }

    /// A replay adapter has no credentials, HTTP client, or live fallback.
    pub fn replay(model: &str, path: &std::path::Path) -> Result<Self, ThinkError> {
        Ok(Self {
            model: model.into(),
            reasoning_effort: None,
            transport: Transport::Replay(recording::Replay::open(&recording::private_path(path)?)?),
        })
    }

    pub fn new(model: &str) -> Result<Self, ThinkError> {
        if model.trim().is_empty() {
            return Err(ThinkError::Configuration("CYNOSURE_LLM_MODEL"));
        }
        let transport = match (
            std::env::var_os("CYNOSURE_MODEL_RECORD"),
            std::env::var_os("CYNOSURE_MODEL_REPLAY"),
        ) {
            (None, Some(path)) => return Self::replay(model, path.as_ref()),
            (record, None) => {
                let writer = record
                    .map(|path| recording::Writer::open(&recording::private_path(path.as_ref())?))
                    .transpose()?;
                Transport::Live(
                    Box::new(Live {
                        http: transport::client()?,
                        store: Store::app()?,
                        refresh: Mutex::new(()),
                        responses_url: RESPONSES_URL.into(),
                        token_url: auth::TOKEN_URL.into(),
                    }),
                    writer,
                )
            }
            (Some(_), Some(_)) => {
                return Err(ThinkError::Configuration(
                    "choose either CYNOSURE_MODEL_RECORD or CYNOSURE_MODEL_REPLAY",
                ));
            }
        };
        Ok(Self {
            model: model.into(),
            reasoning_effort: None,
            transport,
        })
    }
}

impl Live {
    async fn post(&self, body: &Json, tokens: &Tokens) -> Result<Vec<u8>, ThinkError> {
        // Codex Responses can return SSE without a text/event-stream media
        // type. The requested protocol is always SSE; validate its framing
        // and completion in responses::completed, not via the HTTP header.
        let (_, data) = transport::read(
            self.http
                .post(&self.responses_url)
                .headers(tokens.headers()?)
                .json(body),
        )
        .await?;
        Ok(data)
    }

    async fn send(&self, body: &Json) -> Result<Vec<u8>, ThinkError> {
        let tokens = self.store.load()?;
        match self.post(body, &tokens).await {
            Err(ThinkError::HttpStatus(401)) => {}
            other => return other,
        }
        let next = {
            let _guard = self.refresh.lock().await;
            let locked = self.store.lock()?;
            let latest = self.store.load()?;
            if latest.access_token == tokens.access_token {
                let next = auth::refresh(&self.http, &self.token_url, latest).await?;
                locked.save(&next)?;
                next
            } else {
                // Another request or login already rotated the credentials.
                latest
            }
        };
        // Only a 401 triggers one replay. No other HTTP responses, network
        // failures, or SSE errors are retried.
        self.post(body, &next).await
    }
}

impl ChatGptThink {
    async fn turn(
        &self,
        request: &ThinkRequest,
        history: &[ToolTurn],
        mode: ToolMode,
        context: &mut ModelContext,
    ) -> Result<Step, ThinkError> {
        Ok(self.metered_turn(request, history, mode, context).await?.0)
    }

    async fn metered_turn(
        &self,
        request: &ThinkRequest,
        history: &[ToolTurn],
        mode: ToolMode,
        context: &mut ModelContext,
    ) -> Result<(Step, Option<ThinkUsage>), ThinkError> {
        context.stage = crate::ResearchStage::ModelRequest;
        let body = responses::request(
            &self.model,
            self.reasoning_effort,
            request,
            history,
            mode,
            context,
        )?;
        context.stage = crate::ResearchStage::ModelTransport;
        let (reply, writer) = match &self.transport {
            Transport::Replay(replay) => {
                let reply = replay.answer(&body);
                if matches!(reply, Err(ThinkError::ReplayMiss)) {
                    eprintln!("{}", ThinkError::ReplayMiss);
                }
                (reply, None)
            }
            Transport::Live(live, writer) => (live.send(&body).await, writer.as_ref()),
        };
        let envelope = reply.as_deref().ok().map(responses::completed_with_usage);
        if let Some(writer) = writer {
            let usage = envelope.as_ref().and_then(|result| result.as_ref().ok()?.1);
            writer.save(body, &reply, usage)?;
        }
        let Some(envelope) = envelope else {
            return Err(reply.unwrap_err());
        };
        context.stage = crate::ResearchStage::ModelEnvelope;
        let (items, usage) = envelope?;
        context.usage = usage;
        context.stage = crate::ResearchStage::ModelDecode;
        if context.inspect_tool_reply {
            responses::inspect_tool_reply(&items, mode, context)?;
        }
        let step = responses::decode(&request.spec.response, &items, mode)?;
        if matches!(&step, Step::Calls(_)) {
            let mut replay = std::mem::take(&mut context.rejected_items);
            replay.extend(items);
            context.responses.push(replay);
        }
        Ok((step, usage))
    }
}

impl Think for ChatGptThink {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            match self
                .turn(
                    &request,
                    &[],
                    ToolMode::FinalOnly,
                    &mut ModelContext::default(),
                )
                .await?
            {
                Step::Final(value) => Ok(value),
                Step::Calls(_) => Err(ThinkError::StepLimit.into()),
            }
        })
    }

    fn think_metered(&self, request: ThinkRequest) -> ContractFuture<'_, Metered> {
        Box::pin(async move {
            match self
                .metered_turn(
                    &request,
                    &[],
                    ToolMode::FinalOnly,
                    &mut ModelContext::default(),
                )
                .await?
            {
                (Step::Final(value), usage) => Ok(Metered { value, usage }),
                (Step::Calls(_), _) => Err(ThinkError::StepLimit.into()),
            }
        })
    }
}

impl ModelStep for ChatGptThink {
    fn step<'a>(
        &'a self,
        request: &'a ThinkRequest,
        history: &'a [ToolTurn],
        mode: ToolMode,
    ) -> StepFuture<'a> {
        Box::pin(async move {
            self.turn(request, history, mode, &mut ModelContext::default())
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
        Box::pin(self.turn(request, history, mode, context))
    }
}

#[cfg(all(test, unix))]
mod tests;
