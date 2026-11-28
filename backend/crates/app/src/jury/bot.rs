use std::time::Duration;

use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    Admission, State, now,
    usage::{ADMIN, Usage, wall_time},
};
use crate::{Result, meeting_protocol};

const OPEN: &str = "Открыть Cynosure";
const RESET: &str = "Сбросить демо";
const HELP: &str = "Как пользоваться";
const PROTOCOL: &str = "Протокол встречи";
const GREETING: &str =
    "Привет! Я Cynosure, помощник руководителя. Вставьте код приглашения в этот чат.";
const GUIDE: &str = "Cynosure — помощник руководителя. В демо работают настоящие модели на данных организаторов. Вы начинаете утром 10 декабря. Нажмите «Открыть Cynosure» под этим сообщением или в меню бота.

• Ответьте на решение и попробуйте «изменить». Откройте человека, встречу, задачу и «Сдвинет ещё 4 дела».
• Ответьте на вопрос об автоматизации или выберите отправителя из входящих и напишите в Cynosure «Сообщай мне сразу о письмах от [имя отправителя]».
• В Cynosure доступны /задачи, /день и /сценарии. Для черновика из готового пакета отправьте боту «Протокол встречи».
• «Сбросить демо» вернёт вашу копию к началу.";

pub(super) struct Bot {
    client: Client,
    endpoint: Url,
    app: String,
}

#[derive(Deserialize)]
struct Reply<T> {
    ok: bool,
    result: Option<T>,
}

#[derive(Deserialize)]
struct Update {
    update_id: i64,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    chat: Chat,
    from: Option<Sender>,
    text: Option<String>,
}

#[derive(Deserialize)]
struct Chat {
    id: i64,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Sender {
    id: i64,
    is_bot: bool,
}

enum Answer {
    Guide,
    Greeting,
    Reset,
    Refusal,
    Protocol,
    Unavailable,
}

impl Bot {
    pub(super) fn production(token: &str, origin: &str) -> Result<Self> {
        Self::new(
            Url::parse(&format!("https://api.telegram.org/bot{token}/"))?,
            origin,
        )
    }

    pub(super) fn new(endpoint: Url, origin: &str) -> Result<Self> {
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            client,
            endpoint,
            app: format!("{origin}/telegram/"),
        })
    }

    async fn request<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        body: Value,
    ) -> Result<T> {
        let response = self
            .client
            .post(self.endpoint.join(method)?)
            .json(&body)
            .send()
            .await
            .map_err(|_| "Telegram request failed")?;
        if !response.status().is_success() {
            return Err("Telegram returned a non-success HTTP status".into());
        }
        let reply: Reply<T> = response
            .json()
            .await
            .map_err(|_| "invalid Telegram reply")?;
        reply
            .result
            .filter(|_| reply.ok)
            .ok_or_else(|| "Telegram rejected the request".into())
    }

    async fn send_launcher(&self, id: i64, text: &str) -> Result<()> {
        // Telegram accepts one kind of reply markup per message.
        self.send(
            id,
            "Откройте Cynosure кнопкой под следующим сообщением или через меню бота.",
            Some(json!({
                "resize_keyboard": true,
                "keyboard": [[{"text": RESET}, {"text": HELP}]]
            })),
        )
        .await?;
        self.send(
            id,
            text,
            Some(json!({
                "inline_keyboard": [[{"text": OPEN, "web_app": {"url": self.app}}]]
            })),
        )
        .await
    }

    pub(super) async fn send(&self, id: i64, text: &str, markup: Option<Value>) -> Result<()> {
        let mut message = json!({"chat_id":id, "text":text});
        if let Some(markup) = markup {
            message["reply_markup"] = markup;
        }
        self.request::<Value>("sendMessage", message).await?;
        Ok(())
    }

    async fn accept_update(&self, state: &State, usage: &Usage, update: Update) -> Result<()> {
        let Some(message) = update.message else {
            return Ok(());
        };
        let Some(sender) = message.from else {
            return Ok(());
        };
        if message.chat.kind != "private"
            || sender.is_bot
            || sender.id != message.chat.id
            || sender.id <= 0
        {
            return Ok(());
        }
        let Some(text) = message.text.as_deref().map(str::trim) else {
            return Ok(());
        };
        let id = sender.id;
        if matches!(
            text.split_once('@').map_or(text, |(command, _)| command),
            "/usage"
        ) {
            if id == ADMIN {
                let report = usage
                    .report(wall_time())
                    .unwrap_or_else(|_| vec!["Сводка расхода временно недоступна.".into()]);
                for part in report {
                    if self.send(id, &part, None).await.is_err() {
                        eprintln!("usage Telegram reply could not be delivered");
                        break;
                    }
                }
            }
            return Ok(());
        }
        let answer = match self.handle(state, id, text).await {
            Ok(answer) => answer,
            Err(_) => {
                eprintln!("jury Telegram action failed");
                Some(Answer::Unavailable)
            }
        };
        let Some(answer) = answer else { return Ok(()) };
        let (text, launcher) = match answer {
            Answer::Guide => (GUIDE, true),
            Answer::Greeting => (GREETING, false),
            Answer::Reset => (
                "Ваше демо сброшено до утра 10 декабря. Откройте Cynosure заново.",
                true,
            ),
            Answer::Refusal => ("Доступ не предоставлен.", false),
            Answer::Protocol => ("Готовлю черновик протокола. Он появится в Cynosure.", true),
            Answer::Unavailable => ("Демо временно недоступно. Попробуйте ещё раз позже.", false),
        };
        let sent = if launcher {
            self.send_launcher(id, text).await
        } else {
            self.send(id, text, None).await
        };
        if sent.is_err() {
            eprintln!("jury Telegram reply could not be delivered");
        }
        Ok(())
    }

    async fn handle(&self, state: &State, id: i64, text: &str) -> Result<Option<Answer>> {
        let workspace = state.workspace_id(id);
        match text {
            RESET => {
                return Ok(Some(if state.reset(id)? {
                    Answer::Reset
                } else {
                    Answer::Refusal
                }));
            }
            HELP => {
                return Ok(Some(
                    if id == ADMIN || state.resolve(workspace, |_| ())?.is_some() {
                        Answer::Guide
                    } else {
                        Answer::Greeting
                    },
                ));
            }
            PROTOCOL | "/протокол" => {
                let Some(host) = state.resolve(id, |reviewer| reviewer.host.clone())? else {
                    return Ok(Some(Answer::Refusal));
                };
                meeting_protocol::ingest_package(&host, state.meeting.clone()).await?;
                return Ok(Some(Answer::Protocol));
            }
            _ => (),
        }
        let (first, payload) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        let command = first.split_once('@').map_or(first, |(command, _)| command);
        let code = if command == "/start" {
            payload.trim()
        } else {
            text
        };
        if id == ADMIN || workspace != id {
            return Ok(Some(Answer::Guide));
        }
        if command == "/start" && code.is_empty() {
            return Ok(Some(if state.resolve(workspace, |_| ())?.is_some() {
                Answer::Guide
            } else {
                Answer::Greeting
            }));
        }
        Ok(match state.admit(id, code, now())? {
            Admission::Accepted => Some(Answer::Guide),
            Admission::Rejected => Some(Answer::Refusal),
            Admission::Limited => None,
        })
    }

    pub(super) async fn run(&self, state: &State, usage: &Usage) {
        loop {
            if self.poll(state, usage).await.is_err() {
                eprintln!("jury Telegram polling failed");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }

    async fn poll(&self, state: &State, usage: &Usage) -> Result<()> {
        let offset = state.offset()?;
        let updates: Vec<Update> = self
            .request(
                "getUpdates",
                json!({
                    "offset":offset, "timeout":20, "limit":32, "allowed_updates":["message"],
                }),
            )
            .await?;
        for update in updates {
            if update.update_id < state.offset()? {
                continue;
            }
            let next = update
                .update_id
                .checked_add(1)
                .ok_or("invalid Telegram update ID")?;
            self.accept_update(state, usage, update).await?;
            state.advance(next)?;
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests;
