use serde::Deserialize;
use serde_json::Value;

use crate::{OpenAiThink, ThinkError, transport};

/// Billing metadata reported by the provider for one completion. Missing
/// fields stay unknown, including a missing cost on rejected responses.
#[derive(Default)]
pub struct ProviderUsage {
    pub model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub cost: Option<f64>,
}

impl ProviderUsage {
    pub(crate) fn from_json(body: &[u8]) -> Self {
        let Ok(value) = serde_json::from_slice::<Value>(body) else {
            return Self::default();
        };
        let usage = &value["usage"];
        Self {
            model: value["model"].as_str().map(str::to_owned),
            input_tokens: usage["prompt_tokens"].as_u64(),
            output_tokens: usage["completion_tokens"].as_u64(),
            reasoning_tokens: usage["completion_tokens_details"]["reasoning_tokens"].as_u64(),
            cost: usage["cost"]
                .as_f64()
                .filter(|value| value.is_finite() && *value >= 0.0),
        }
    }
}

#[derive(Deserialize)]
pub struct OpenRouterKeyUsage {
    #[serde(rename = "limit_remaining")]
    pub remaining: Option<f64>,
    #[serde(rename = "usage")]
    pub spent: f64,
    #[serde(rename = "usage_daily")]
    pub daily: f64,
}

impl OpenAiThink {
    /// Reads the OpenRouter cap and spend for the same inference credential.
    pub async fn openrouter_key_usage(&self) -> Result<OpenRouterKeyUsage, ThinkError> {
        #[derive(Deserialize)]
        struct Reply {
            data: OpenRouterKeyUsage,
        }
        let mut endpoint = self.endpoint.clone();
        endpoint
            .path_segments_mut()
            .map_err(|_| ThinkError::InvalidResponse)?
            .pop()
            .pop()
            .push("key");
        let mut request = self.http.get(endpoint);
        if let Some(auth) = &self.authorization {
            request = request.header(reqwest::header::AUTHORIZATION, auth.clone());
        }
        let (sse, body) = transport::read(request).await?;
        if sse {
            return Err(ThinkError::InvalidResponse);
        }
        let reply: Reply =
            serde_json::from_slice(&body).map_err(|_| ThinkError::InvalidResponse)?;
        Ok(reply.data)
    }
}
