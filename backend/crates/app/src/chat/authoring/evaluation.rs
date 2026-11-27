//! Explicit local verification on an approved archive. No server, mailbox or
//! external delivery integration is installed; the only live plugin is web.
use std::{
    io::{IsTerminal, Write},
    path::Path,
    sync::Arc,
};

use cynosure_contract::chat::{
    ChatAnswer, ChatBody, ChatDecision, ChatPageRevision, ChatSend, TextPart,
};
use cynosure_llm_client::ChatGptThink;

use super::*;
use crate::{DemoClock, UserStorage, demo_import};

/// Executed by the local acceptance example, never by the served app.
pub async fn accept_chat_mail_workflow(
    archive: &Path,
    git: &Path,
    request: &str,
    matching_id: &str,
    other_id: &str,
) -> Result<()> {
    if !std::io::stdin().is_terminal()
        || matching_id == other_id
        || request.trim().is_empty()
        || !git.is_absolute()
    {
        return Err("acceptance needs interactive stdin, absolute Git path, a request and two distinct inbox IDs".into());
    }
    let scratch = Path::new("tmp");
    std::fs::create_dir_all(scratch)?;
    let dir = tempfile::tempdir_in(scratch.canonicalize()?)?;
    let actor = "local-reviewer";
    let clock = Arc::new(DemoClock::System);
    let db = dir.path().join("acceptance.sqlite");
    let mut inbox = demo_import::trial_mail(archive).map_err(|_| "could not load archive mail")?;
    let select = |inbox: &mut Vec<Value>, id: &str| -> Result<Value> {
        let index = inbox.iter().position(|mail| {
            matches!(mail, Value::Record(fields) if matches!(fields.get("id"), Some(Value::Text(mail_id)) if mail_id == id))
        }).ok_or("requested inbox ID not found")?;
        Ok(inbox.swap_remove(index))
    };
    let target = select(&mut inbox, matching_id)?;
    let other = select(&mut inbox, other_id)?;
    demo_import::import(archive, &db)
        .await
        .map_err(|_| "could not import approved demo archive")?;
    let storage = UserStorage::new(db, clock)?.with_chat_mail_workflows(actor.into(), git)?;
    let think = ChatGptThink::from_env()?;
    let model_name = std::env::var("CYNOSURE_LLM_MODEL")?;
    let effort = std::env::var("CYNOSURE_LLM_REASONING_EFFORT")
        .unwrap_or_else(|_| "provider default".into());
    println!("Provider: ChatGPT; model: {model_name}; reasoning effort: {effort}");
    let host = UserHost::open(&storage, Arc::new(crate::NoModel), |channels| {
        mail::register(channels).map(|_| ())
    })?;
    let inbox = mail::register(&mut storage.open_channels()?)?;
    let user = host
        .chat
        .send(
            host.clock.now_ms(),
            ChatSend {
                text: request.into(),
                reply_to: None,
            },
        )?
        .ok_or("empty request")?;
    crate::chat::step_replies(&host, &think).await?;
    let history = host.chat.history(None, 16)?;
    let reply = history
        .messages
        .iter()
        .find(|m| m.reply_to.is_some_and(|r| r.message == user.id))
        .ok_or("no chat reply")?;
    let [page] = reply.body.pages() else {
        if let ChatBody::Assistant { text } = &reply.body {
            println!("{}", plain_text(text));
        }
        return Err("model did not propose a workflow".into());
    };
    println!("{}", plain_text(&page.card.question));
    if let Some(extra) = &page.card.extra {
        println!("{}", plain_text(extra));
    }
    let notices = || -> Result<Vec<String>> {
        Ok(host
            .chat
            .history(None, 16)?
            .messages
            .into_iter()
            .filter_map(|m| match m.body {
                ChatBody::Service { text } => Some(plain_text(&text)),
                _ => None,
            })
            .collect())
    };
    inbox
        .publish_event(mail::RECEIVED.into(), None, target.clone())
        .await?;
    for _ in 0..8 {
        host.drive_once().await;
    }
    if !notices()?.is_empty() || !host.workflow_rules(actor)?.is_empty() {
        return Err("unexpected activation or notification before approval".into());
    }
    print!("Type YES to approve this exact card and replay the two selected events: ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if answer.trim() != "YES" {
        return Err("not approved; no rule activated".into());
    }
    if !host
        .decide_workflow(
            actor,
            ChatDecision {
                target: ChatPageRevision {
                    message: reply.id,
                    page: page.id,
                    revision: page.revision,
                },
                answer: ChatAnswer::Yes,
            },
        )
        .await?
    {
        return Err("shown card was not approvable".into());
    }
    inbox
        .publish_event(mail::RECEIVED.into(), None, other)
        .await?;
    for _ in 0..8 {
        host.drive_once().await;
    }
    if !notices()?.is_empty() {
        return Err("nonmatching event produced a notification".into());
    }
    inbox
        .publish_event(mail::RECEIVED.into(), None, target)
        .await?;
    for _ in 0..8 {
        host.drive_once().await;
    }
    let [notice]: [String; 1] = notices()?
        .try_into()
        .map_err(|_| "expected exactly one matching notification")?;
    println!(
        "Chat feed: {notice}\nPASS: no pre-approval or nonmatching notification; one matching notification after approval."
    );
    Ok(())
}

fn plain_text(parts: &[TextPart]) -> String {
    parts
        .iter()
        .map(|p| match p {
            TextPart::Text { text } => text.as_str(),
            TextPart::Entity { label, .. } => label.as_str(),
        })
        .flat_map(str::chars)
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}
