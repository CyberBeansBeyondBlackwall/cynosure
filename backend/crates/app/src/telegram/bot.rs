use std::time::Duration;

use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};

use super::Outcome;

pub(super) struct Bot {
    client: Client,
    endpoint: Url,
    recipient: i64,
}

#[derive(Serialize)]
struct Message<'a> {
    chat_id: i64,
    text: &'a str,
    link_preview_options: LinkPreviewOptions,
}

#[derive(Serialize)]
struct LinkPreviewOptions {
    is_disabled: bool,
}

#[derive(Deserialize)]
struct Reply {
    ok: bool,
}

fn client(https_only: bool) -> Outcome<Client> {
    Client::builder()
        .https_only(https_only)
        .http1_only()
        .pool_max_idle_per_host(0)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "could not initialize Telegram HTTP client")
}

impl Bot {
    pub(super) fn production(token: &str, recipient: i64) -> Outcome<Self> {
        let endpoint = Url::parse(&format!("https://api.telegram.org/bot{token}/sendMessage"))
            .map_err(|_| "could not initialize Telegram endpoint")?;
        Ok(Self {
            client: client(true)?,
            endpoint,
            recipient,
        })
    }

    #[cfg(test)]
    pub(super) fn mock(endpoint: Url, recipient: i64) -> Self {
        Self {
            client: client(false).unwrap(),
            endpoint,
            recipient,
        }
    }

    pub(super) async fn send(&self, text: &str) -> Outcome<()> {
        let response = self
            .client
            .post(self.endpoint.clone())
            .json(&Message {
                chat_id: self.recipient,
                text,
                link_preview_options: LinkPreviewOptions { is_disabled: true },
            })
            .send()
            .await
            .map_err(|_| "Telegram request status unknown; not retried")?;
        if !response.status().is_success() {
            return Err("Telegram returned a non-success HTTP status; not retried");
        }
        let reply = response
            .json::<Reply>()
            .await
            .map_err(|_| "Telegram reply unreadable; not retried")?;
        if !reply.ok {
            return Err("Telegram rejected the request; not retried");
        }
        Ok(())
    }
}
