use axum::{
    body::{Body, to_bytes},
    extract::{FromRequestParts, Request},
    http::{HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use cynosure_contract::chat::{ChatLink, ChatPageRevision};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{SelectedUser, WebError, blocking};

const NOTICE: &str = "x-cynosure-action-reported";
const ID: &str = "x-cynosure-action-id";

pub(super) async fn deduplicate(request: Request, next: Next) -> Response {
    if request.method() != Method::POST || !request.headers().contains_key(ID) {
        return next.run(request).await;
    }
    match identified(request, next).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn identified(request: Request, next: Next) -> Result<Response, WebError> {
    let (mut parts, body) = request.into_parts();
    let SelectedUser(user) = SelectedUser::from_request_parts(&mut parts, &()).await?;
    let supplied_id = parts.headers.get(ID).ok_or_else(WebError::bad_request)?;
    let id = supplied_id
        .to_str()
        .ok()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(WebError::bad_request)?;
    let path = parts.uri.path();
    if path == "/chat" || path.ends_with("/api/chat") {
        // Message insertion already records this key in the chat transaction.
        parts.headers.insert(
            "x-cynosure-send-id",
            HeaderValue::from_str(&id.to_string()).expect("UUID header"),
        );
        parts
            .headers
            .insert("x-cynosure-outbox-scope", user.outbox_scope);
    }
    let bytes = to_bytes(body, 2 * 1024 * 1024)
        .await
        .map_err(|_| WebError::bad_request())?;
    let mut digest = Sha256::new();
    digest.update(parts.uri.to_string().as_bytes());
    digest.update([0]);
    digest.update(&bytes);
    let path = path.to_owned();
    let payload = serde_json::from_slice::<serde_json::Value>(&bytes).ok();
    let target_value = payload.as_ref().map(|value| {
        value
            .get("target")
            .or_else(|| value.get("reply_to"))
            .unwrap_or(value)
    });
    let revision = target_value
        .and_then(|value| serde_json::from_value::<ChatPageRevision>(value.clone()).ok());
    let target = revision
        .map(|revision| ChatLink {
            message: revision.message,
            page: Some(revision.page),
        })
        .or_else(|| {
            target_value.and_then(|value| serde_json::from_value::<ChatLink>(value.clone()).ok())
        });
    let fingerprint = format!("{:x}", digest.finalize());
    let request = Request::from_parts(parts, Body::from(bytes));

    // Keep the handler and receipt together when a client times out or leaves.
    tokio::spawn(async move {
        let host = user.host;
        let _guard = host.web_actions.lock().await;
        let chat = host.clone();
        let id = id.to_string();
        let stored = {
            let chat = chat.clone();
            let id = id.clone();
            blocking(move || chat.chat.action_receipt(&id).map_err(WebError::internal)).await?
        };
        if let Some((key, code, content_type, body, reported)) = stored {
            if key != fingerprint {
                return Err(WebError::stale());
            }
            let mut response = Response::new(Body::from(body));
            *response.status_mut() = StatusCode::from_u16(code).map_err(WebError::internal)?;
            if let Some(content_type) = content_type {
                response.headers_mut().insert(
                    axum::http::header::CONTENT_TYPE,
                    HeaderValue::from_str(&content_type).map_err(WebError::internal)?,
                );
            }
            let reported = reported
                || if !response.status().is_success()
                    && (path == "/chat/decisions" || path.ends_with("/api/chat/decisions"))
                    && let Some(revision) = revision
                {
                    let chat = chat.clone();
                    blocking(move || {
                        chat.chat
                            .missed_action_reported(revision)
                            .map_err(WebError::internal)
                    })
                    .await?
                } else {
                    false
                };
            if reported {
                response
                    .headers_mut()
                    .insert(NOTICE, HeaderValue::from_static("1"));
            }
            return Ok(response);
        }

        let response = next.run(request).await;
        let status = response.status();
        if !status.is_success()
            && !matches!(
                status.as_u16(),
                400 | 403 | 404 | 409 | 410 | 413 | 415 | 422
            )
        {
            return Ok(response);
        }
        let (mut parts, body) = response.into_parts();
        let was_reported = if !status.is_success()
            && (path == "/chat/decisions" || path.ends_with("/api/chat/decisions"))
            && let Some(revision) = revision
            && let Some(text) = rejection_path(&path, status)
        {
            let chat = chat.clone();
            blocking(move || {
                let store = &chat.chat;
                if !store
                    .missed_action_reported(revision)
                    .map_err(WebError::internal)?
                {
                    return Ok(false);
                }
                let title = super::chat::decision_caption(store, revision)?;
                let updated =
                    title.map_or_else(|| text.to_owned(), |title| format!("«{title}». {text}"));
                store
                    .update_missed_action(revision, &updated)
                    .map_err(WebError::internal)
            })
            .await?
        } else {
            false
        };
        let notice = if status.is_success() || was_reported {
            None
        } else {
            rejection_path(&path, status).map(|text| (host.clock.now_ms(), text, target))
        };
        let reported = notice.is_some() || was_reported;
        if reported {
            parts.headers.insert(NOTICE, HeaderValue::from_static("1"));
        }
        let bytes = to_bytes(body, usize::MAX)
            .await
            .map_err(WebError::internal)?;
        let payload = bytes.clone();
        let content_type = parts
            .headers
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        blocking(move || {
            chat.chat
                .record_action(
                    &id,
                    &fingerprint,
                    status.as_u16(),
                    content_type.as_deref(),
                    &payload,
                    notice,
                )
                .map_err(WebError::internal)
        })
        .await?;
        Ok(Response::from_parts(parts, Body::from(bytes)))
    })
    .await
    .map_err(WebError::internal)?
}

fn rejection_path(path: &str, status: StatusCode) -> Option<&'static str> {
    let path = path.rsplit_once("/api").map_or(path, |(_, path)| path);
    match path {
        "/chat/decisions" if status == StatusCode::CONFLICT => {
            Some("Ответ не сохранился — карточка уже изменилась. Откройте её и выберите снова.")
        }
        "/chat/decisions" | "/chat/decisions/revise" | "/chat/decisions/undo" => Some(
            "Этот вариант решения больше недоступен. Откройте карточку и проверьте, что можно сделать.",
        ),
        "/chat" => Some("Сообщение не сохранилось. Проверьте текст и отправьте его снова."),
        "/todo" => {
            Some("Отметка задачи не сохранилась. Откройте «Задачи» и проверьте её состояние.")
        }
        "/workflows/rules" => {
            Some("Изменение сценария не сохранилось. Откройте его текущую схему.")
        }
        "/chat/automation" => Some("Правило не сохранилось. Проверьте текущий выбор в настройках."),
        "/assistant-name" => Some("Имя ассистента не сохранилось. Выберите другое в настройках."),
        "/assistant-profile" => {
            Some("Правка настроек не сохранилась. Откройте текущую версию и внесите её снова.")
        }
        _ => None,
    }
}
