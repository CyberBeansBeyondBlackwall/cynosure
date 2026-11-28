use std::collections::{HashMap, HashSet};

use cynosure_contract::{
    approval::{ApprovalRequest, ApprovalVerdict},
    channel::{Direction, InvocationRef, NodeOutcome, Payload, StreamKey},
    chat::*,
    journal::Journal,
    types::Value,
};
use cynosure_flow_executor::{Error as FlowError, Status};
use cynosure_memory_store::QuestionAnswer;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::widget;
use crate::{Result, UserHost, api, web::inbox, web_ask};

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) enum Authority {
    Ask {
        sequence: u64,
        invocation: InvocationRef,
    },
    Approval(InvocationRef),
    Structure {
        event: i64,
        yes: String,
        no: String,
    },
}

impl Authority {
    pub(crate) fn decision(self, answer: ChatAnswer) -> api::Decision {
        let yes_answer = matches!(answer, ChatAnswer::Yes);
        match self {
            Self::Ask { sequence, .. } => api::Decision::Ask {
                token: sequence.to_string(),
                decision: if yes_answer {
                    api::AskDecision::Approve
                } else {
                    api::AskDecision::Reject
                },
            },
            Self::Approval(invocation) => api::Decision::Approval {
                run: invocation.run.0,
                invocation: invocation.invocation.0,
                verdict: if yes_answer {
                    api::Verdict::Approved
                } else {
                    api::Verdict::Denied
                },
            },
            Self::Structure { event, yes, no } => api::Decision::Structure {
                event: event.to_string(),
                key: if yes_answer { yes } else { no },
                target: None,
            },
        }
    }
}

pub(crate) async fn sync(host: &UserHost) -> Result<()> {
    let _guard = host.chat_sync.lock().await;
    reconcile(host).await
}

pub(crate) async fn reconcile(host: &UserHost) -> Result<()> {
    // Pending decisions go into the morning being composed, not into
    // messages of their own that the morning would empty a moment later.
    if host.compose.holds_decisions() {
        return Ok(());
    }
    for (authority, page) in update_existing(host).await? {
        let key = format!("decision/{}", serde_json::to_string(&authority)?);
        let body = ChatBody::Decisions {
            pages: vec![page.clone()],
        };
        host.chat
            .publish(&key, host.clock.now_ms(), body, None, &[(authority, page)])?;
    }
    Ok(())
}

pub(super) async fn update_existing(host: &UserHost) -> Result<Vec<(Authority, DecisionPage)>> {
    let structures = structures(host).await?;
    let live: HashSet<_> = structures.iter().map(|(a, _)| a.clone()).collect();
    let mut pages = new_pages(host, structures).await?;
    let mut answers = None;
    for (link, authority, state) in host.chat.authorities()? {
        if !matches!(state, DecisionState::Pending | DecisionState::Revising)
            && matches!(authority, Authority::Ask { .. })
        {
            continue;
        }
        let mut reversal = None;
        let mut change_until = None;
        let mut receipt = None;
        let next = match &authority {
            Authority::Ask { invocation, .. } => {
                if answers.is_none() {
                    answers = Some(ask_answers(host).await?);
                }
                match answers
                    .as_ref()
                    .and_then(|answers| answers.get(invocation))
                    .map(String::as_str)
                {
                    Some("approve") => DecisionState::Approved,
                    Some("reject") => DecisionState::Rejected,
                    Some("comment") => {
                        // Existing review loops issue the replacement as a new
                        // command in the same run. Never approve altered text
                        // against the original immutable command.
                        if let Some(i) = pages.iter().position(|(a,_)| matches!(a, Authority::Ask {invocation: next, ..} if next.run == invocation.run)) {
                            let (next, page) = pages.remove(i);
                            host.chat.transition(link, &authority, DecisionState::Pending, Some((next, page.card)), None)?;
                            continue;
                        }
                        match host.status(&invocation.run).await {
                            Ok(
                                Status::Completed { .. } | Status::Failed { .. } | Status::Denied,
                            ) => DecisionState::Closed,
                            Err(e) if inactive(&e) => DecisionState::Closed,
                            Err(e) => return Err(e),
                            _ => DecisionState::Revising,
                        }
                    }
                    _ => match host.status(&invocation.run).await {
                        Ok(Status::AwaitingReply { request })
                            if request.invocation == *invocation =>
                        {
                            DecisionState::Pending
                        }
                        Err(e) if !inactive(&e) => return Err(e),
                        _ => DecisionState::Closed,
                    },
                }
            }
            Authority::Approval(invocation) => {
                match host.executor.approval_decisions(&invocation.run).await {
                    Ok(decisions) => match decisions
                        .into_iter()
                        .find(|d| d.invocation == *invocation)
                        .map(|d| d.verdict)
                    {
                        Some(ApprovalVerdict::Approved) => {
                            if let Some(result) = host.executor.approval_result(invocation).await? {
                                receipt = exact_receipt(host, result).await?;
                            }
                            DecisionState::Approved
                        }
                        Some(ApprovalVerdict::Denied) => DecisionState::Rejected,
                        None => match host.executor.status(&invocation.run).await {
                            Ok(Status::ApprovalGrace {
                                request,
                                due_ms,
                                approved,
                            }) if request.invocation == *invocation => {
                                change_until = Some(due_ms);
                                if approved {
                                    DecisionState::Approved
                                } else {
                                    DecisionState::Rejected
                                }
                            }
                            Ok(Status::AwaitingApproval(ref request))
                                if request.invocation != *invocation =>
                            {
                                if let Some(i) = pages.iter().position(|(a,_)| matches!(a, Authority::Approval(next) if *next == request.invocation)) {
                                    let (next, page) = pages.remove(i);
                                    host.chat.transition_timed(link, &authority, DecisionState::Pending, Some((next, page.card)), None, (None, None))?;
                                    continue;
                                }
                                DecisionState::Closed
                            }
                            Ok(Status::AwaitingApproval(request))
                                if request.invocation == *invocation =>
                            {
                                DecisionState::Pending
                            }
                            Ok(_) | Err(FlowError::MissingRun | FlowError::CatalogChanged) => {
                                DecisionState::Closed
                            }
                            Err(e) => return Err(e.into()),
                        },
                    },
                    Err(FlowError::MissingRun | FlowError::CatalogChanged) => DecisionState::Closed,
                    Err(e) => return Err(e.into()),
                }
            }
            Authority::Structure { .. } if live.contains(&authority) => DecisionState::Pending,
            Authority::Structure { event, .. } => {
                let reader = host.memory.reader();
                let event = *event;
                match tokio::task::spawn_blocking(move || reader.question_answer(event)).await?? {
                    Some(QuestionAnswer::Accepted) => DecisionState::Approved,
                    Some(QuestionAnswer::SynonymMerge(event)) => {
                        reversal = Some(event);
                        DecisionState::Approved
                    }
                    Some(QuestionAnswer::Rejected) => DecisionState::Rejected,
                    None => DecisionState::Closed,
                }
            }
        };
        host.chat.transition_timed(
            link,
            &authority,
            next,
            None,
            reversal,
            (change_until, receipt),
        )?;
    }
    Ok(pages)
}

async fn exact_receipt(
    host: &UserHost,
    result: cynosure_flow_executor::ApprovalResult,
) -> Result<Option<DecisionReceipt>> {
    let request = result.request;
    let local_notice = crate::host::is_local_notice(&request.node);
    let review = request.node.plugin == crate::triage::STUB && request.node.name == "review";
    let approval =
        inbox::present_approval(request.clone()).map_err(|_| "missing receipt presentation")?;
    let object = approval
        .recipient
        .into_iter()
        .chain(approval.subject)
        .collect::<Vec<_>>()
        .join(" · ");
    let target = if object.is_empty() {
        approval.text
    } else {
        object
    };
    if !result.succeeded {
        return Ok(Some(DecisionReceipt::Failed {
            action: format!("{}: {target}", approval.title),
        }));
    }
    let (action, at_ms) = if local_notice {
        // A successful web result follows an idempotent durable publication.
        // Use the publication's own clock time, not the grace or poll time.
        let Some(at) = notice_time(host, &request.invocation).await? else {
            return Ok(None);
        };
        (
            if request.node.name == crate::host::TIMED_NOTICE {
                format!("Опубликовано в чате: {target} · без внешней отправки")
            } else {
                format!("Опубликовано в чате: {target}")
            },
            at,
        )
    } else if request.node == crate::meeting_protocol::join_node() {
        (
            format!("Встреча поставлена в очередь: «{target}»"),
            result.observed_at_ms,
        )
    } else {
        // The other supported exact adapters are simulations or local review.
        let label = if review {
            "Отмечено для проверки"
        } else {
            "Симуляция выполнена"
        };
        (
            format!("{label}: {target} · без внешней отправки"),
            result.observed_at_ms,
        )
    };
    Ok(Some(DecisionReceipt::Completed { action, at_ms }))
}

async fn notice_time(host: &UserHost, invocation: &InvocationRef) -> Result<Option<i64>> {
    let stream = StreamKey {
        plugin: "web".into(),
        direction: Direction::Outbound,
    };
    let mut after = 0;
    loop {
        let rows = host.journal.read_after(stream.clone(), after, 128).await?;
        if rows.is_empty() {
            return Ok(None);
        }
        for row in rows {
            after = row.sequence;
            if matches!(row.payload, Payload::Command {invocation: id, ..} if id == *invocation) {
                return host.chat.publication_time(&format!("web/{after}"));
            }
        }
    }
}

fn inactive(error: &crate::Error) -> bool {
    matches!(
        error.downcast_ref(),
        Some(FlowError::MissingRun | FlowError::CatalogChanged)
    )
}

pub(crate) async fn publish(
    host: &UserHost,
    command: &cynosure_plugin_channels::ReceivedCommand,
) -> Result<()> {
    let _guard = host.chat_sync.lock().await;
    widget::publish_command(host, command).await
}

async fn ask_answers(host: &UserHost) -> Result<HashMap<InvocationRef, String>> {
    let mut cursor = 0;
    let mut answers = HashMap::new();
    loop {
        let rows = host
            .journal
            .read_after(
                StreamKey {
                    plugin: "web".into(),
                    direction: Direction::Inbound,
                },
                cursor,
                128,
            )
            .await?;
        if rows.is_empty() {
            return Ok(answers);
        }
        for row in rows {
            cursor = row.sequence;
            if let Payload::Result {
                invocation,
                outcome: NodeOutcome::Succeeded { outputs },
            } = row.payload
                && let Some(Value::Sum { variant, .. }) = outputs.get("decision")
            {
                answers.entry(invocation).or_insert_with(|| variant.clone());
            }
        }
    }
}

async fn new_pages(
    host: &UserHost,
    structures: Vec<(Authority, DecisionPage)>,
) -> Result<Vec<(Authority, DecisionPage)>> {
    let mut pages = vec![];
    for (ask, invocation) in web_ask::pending_with_invocation(host).await? {
        let a = Authority::Ask {
            sequence: ask.token.parse()?,
            invocation,
        };
        let extra = None;
        let card = DecisionCard {
            question: plain("Одобрить этот черновик?"),
            extra,
            draft: Some(ChatDraft {
                caption: plain(ask.draft.recipient),
                text: ask.draft.text,
                scenario: None,
            }),
            yes_label: "Одобрить".into(),
            no_label: "Отклонить".into(),
            yes_outcome: None,
            no_outcome: None,
        };
        pages.push((a, page(DecisionKind::DraftReview, card)));
    }
    for run in host.executor.runs().await? {
        match host.executor.status(&run).await {
            Ok(Status::AwaitingApproval(request)) => {
                let invocation = request.invocation.clone();
                let editable = approval_text_port(&request).is_some();
                let is_mail = request.node.plugin == crate::triage::STUB;
                let sends_mail = is_mail
                    && matches!(request.node.name.as_str(), "reply" | "forward" | "delegate");
                let is_review = is_mail && request.node.name.as_str() == "review";
                let shows_message = sends_mail
                    || crate::host::is_local_notice(&request.node)
                    || request.node == crate::meeting_protocol::join_node()
                    || request.node == crate::meeting_protocol::mail_node();
                let respond_by = inbox::response_deadline(&request);
                let approval = inbox::present_approval(request)?;
                let title = if is_review {
                    "Подтвердить запрос по письму"
                } else {
                    &approval.title
                };
                let question = match (is_mail, approval.subject.as_deref()) {
                    (true, Some(subject)) if !subject.trim().is_empty() => {
                        format!("{title} «{subject}»?")
                    }
                    _ => format!("{title}?"),
                };
                let caption = [approval.recipient, approval.subject]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ");
                let card = DecisionCard {
                    question: plain(question),
                    extra: (!is_mail).then(|| plain(approval.reason)),
                    draft: shows_message.then(|| ChatDraft {
                        caption: plain(caption),
                        text: approval.text,
                        scenario: None,
                    }),
                    yes_label: if sends_mail {
                        "Отправить"
                    } else {
                        "Подтвердить действие"
                    }
                    .into(),
                    no_label: "Отказать".into(),
                    yes_outcome: None,
                    no_outcome: None,
                };
                let mut page = page(DecisionKind::ExactApproval, card);
                page.editable = editable.then_some(true);
                page.respond_by = respond_by;
                if is_mail && let Some(card) = host.mail_card(&invocation).await? {
                    card.apply(&mut page);
                }
                pages.push((Authority::Approval(invocation), page));
            }
            Ok(_) | Err(FlowError::MissingRun | FlowError::CatalogChanged) => (),
            Err(e) => return Err(e.into()),
        }
    }
    pages.extend(structures);
    let mut new = vec![];
    for (a, mut p) in pages {
        if !host.chat.seen(&a)? {
            if host.demo_replay {
                p.id = PageId(crate::demo_starters::stable_id(
                    "decision-page",
                    &serde_json::to_string(&a)?,
                ));
            }
            new.push((a, p));
        }
    }
    Ok(new)
}

/// One phone line of a source record for the card's grey subline: its first
/// non-empty line with collapsed whitespace, cut with «…».
fn subline(evidence: &str) -> Option<String> {
    const MAX: usize = 56;
    let line = evidence
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|line| !line.is_empty())?;
    Some(if line.chars().count() > MAX {
        let cut: String = line.chars().take(MAX - 1).collect();
        format!("{}…", cut.trim_end())
    } else {
        line
    })
}

#[cfg(test)]
#[test]
fn structure_evidence_becomes_one_short_line() {
    assert_eq!(subline("\n  id,name\n1,Тест"), Some("id,name".into()));
    assert_eq!(subline(" \n\t"), None);
    let long = subline(&"слово ".repeat(30)).unwrap();
    assert!(long.ends_with('…') && long.chars().count() <= 56 && !long.contains('\n'));
}

async fn structures(host: &UserHost) -> Result<Vec<(Authority, DecisionPage)>> {
    use cynosure_memory_store::{ChoiceKind, QuestionKind};
    let reader = host.memory.reader();
    tokio::task::spawn_blocking(move || {
        let mut cursor = 0;
        let mut pages = vec![];
        loop {
            let questions = reader.open_questions(cursor, 128)?;
            if questions.is_empty() {
                return Ok(pages);
            }
            for q in questions {
                cursor = q.event;
                let [one, two] = q.choices;
                let (yes, no) = if matches!(
                    one.kind(),
                    ChoiceKind::ApproveTag | ChoiceKind::ConfirmMatch
                ) {
                    (one, two)
                } else {
                    (two, one)
                };
                let (question, yes_label, no_label) = match q.kind {
                    QuestionKind::PhantomTag { label } => (
                        plain(format!("Добавить метку «{label}»?")),
                        "Добавить",
                        "Отклонить",
                    ),
                    QuestionKind::UncertainMatch { from, into } => {
                        let link = |id: String, label: &str| {
                            Uuid::parse_str(&id).map_or_else(
                                |_| TextPart::Text { text: label.into() },
                                |id| TextPart::Entity {
                                    id: ChatEntityId(id),
                                    label: label.into(),
                                },
                            )
                        };
                        (
                            vec![
                                TextPart::Text {
                                    text: "Подтвердить совпадение: ".into(),
                                },
                                link(from.0, "исходная запись"),
                                TextPart::Text {
                                    text: " и ".into()
                                },
                                link(into.0, "основная запись"),
                                TextPart::Text { text: "?".into() },
                            ],
                            "Объединить",
                            "Оставить отдельно",
                        )
                    }
                };
                let evidence = reader.source(&q.evidence)?;
                let card = DecisionCard {
                    question,
                    extra: evidence.as_deref().and_then(subline).map(plain),
                    draft: None,
                    yes_label: yes_label.into(),
                    no_label: no_label.into(),
                    yes_outcome: None,
                    no_outcome: None,
                };
                pages.push((
                    Authority::Structure {
                        event: cursor,
                        yes: yes.presentation_key(),
                        no: no.presentation_key(),
                    },
                    page(DecisionKind::Structure, card),
                ));
            }
        }
    })
    .await?
}

fn page(kind: DecisionKind, card: DecisionCard) -> DecisionPage {
    DecisionPage {
        id: PageId(Uuid::new_v4()),
        revision: 1,
        kind,
        card,
        previous_drafts: vec![],
        state: DecisionState::Pending,
        undoable: false,
        change_until: None,
        respond_by: None,
        receipt: None,
        editable: None,
        repeats: None,
        requester_plural: None,
    }
}

// Never treat a calendar/date preview, recipient, slot, or model instructions
// as editable body text. Known effect adapters declare a plain message port.
pub(crate) fn approval_text_port(request: &ApprovalRequest) -> Option<&'static str> {
    (crate::host::is_local_notice(&request.node)
        || request.node == crate::meeting_protocol::mail_node()
        || (request.node.plugin == crate::triage::STUB && request.node.name == "reply"))
        .then_some("message")
}
