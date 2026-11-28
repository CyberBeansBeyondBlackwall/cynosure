use std::collections::{HashMap, HashSet};

use cynosure_contract::{
    approval::{ApprovalRequest, ApprovalVerdict},
    channel::{Direction, InvocationRef, NodeOutcome, Payload, StreamKey},
    chat::*,
    journal::Journal,
    types::Value,
};
use cynosure_flow_executor::{ApprovalFailure, ApprovalResult, Error as FlowError, Status};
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
    let mut missed = Vec::new();
    for (link, authority, state) in host.chat.authorities()? {
        if !matches!(state, DecisionState::Pending | DecisionState::Revising)
            && matches!(authority, Authority::Ask { .. })
        {
            continue;
        }
        let mut reversal = None;
        let mut change_until = None;
        let mut receipt = None;
        let mut result = None;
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
                            result = host.executor.approval_result(invocation).await?;
                            if let Some(observed) = &result {
                                receipt = exact_receipt(host, observed).await?;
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
        if let Authority::Approval(invocation) = &authority
            && matches!(next, DecisionState::Approved | DecisionState::Closed)
            && let Some((target, message)) =
                execution_delay(host, link, invocation, result.as_ref(), &mut receipt).await?
        {
            missed.push((target, message));
        }
        host.chat.transition_timed(
            link,
            &authority,
            next,
            None,
            reversal,
            (change_until, receipt),
        )?;
    }
    host.chat
        .publish_missed_actions(host.clock.now_ms(), &missed)?;
    Ok(pages)
}

async fn execution_delay(
    host: &UserHost,
    link: ChatLink,
    invocation: &InvocationRef,
    result: Option<&ApprovalResult>,
    receipt: &mut Option<DecisionReceipt>,
) -> Result<Option<(ChatPageRevision, String)>> {
    let Some((revision, due)) = host
        .chat
        .execution_plan(&Authority::Approval(invocation.clone()))?
    else {
        return Ok(None);
    };
    let report_after = due.saturating_add(host.missed_action_grace_ms);
    if host.clock.now_ms() < report_after || result.is_some_and(|result| result.succeeded) {
        return Ok(None);
    }
    let page = link.page.ok_or("expected approval page")?;
    let target = ChatPageRevision {
        message: link.message,
        page,
        revision,
    };
    let evidence = match receipt {
        Some(DecisionReceipt::Completed { .. }) => None,
        Some(DecisionReceipt::Failed { .. }) => {
            let reason = match result.and_then(|result| result.failure) {
                Some(ApprovalFailure::InvalidReply) => {
                    "сервис прислал ответ, по которому нельзя подтвердить выполнение"
                }
                Some(ApprovalFailure::ServiceRejected) => {
                    "сервис сообщил, что не смог выполнить действие"
                }
                None => "причина прежнего отказа не сохранилась",
            };
            Some((
                reason,
                "Проверьте состояние действия перед повторным запуском.",
                Miss::Terminal,
            ))
        }
        _ => match host.executor.status(&invocation.run).await {
            Ok(Status::ApprovalGrace { request, .. }) if request.invocation == *invocation => {
                Some((
                    "планировщик ещё не запустил действие",
                    "Сделаю, как только появится возможность запустить действие.",
                    Miss::Waiting,
                ))
            }
            Ok(Status::AwaitingReply { request }) if request.invocation == *invocation => {
                // The local action is confirmed as soon as the publication
                // exists, even if the executor has yet to consume its reply.
                if (crate::host::is_local_notice(&request.node)
                    && notice_time(host, invocation).await?.is_some())
                    || host.executor.approval_reply_arrived(&request).await?
                {
                    None
                } else {
                    Some((
                        "ещё жду ответа сервиса",
                        "Сделаю, как только он ответит.",
                        Miss::Waiting,
                    ))
                }
            }
            Ok(Status::Failed { .. }) => Some((
                "запуск остановился до подтверждения выполнения",
                "Проверьте состояние действия перед повторным запуском.",
                Miss::Terminal,
            )),
            Err(FlowError::MissingRun) => Some((
                "запуск больше недоступен",
                "Откройте текущую карточку и проверьте, можно ли выполнить действие.",
                Miss::Terminal,
            )),
            Err(FlowError::CatalogChanged) => Some((
                "сценарий изменился после подтверждения",
                "Откройте текущую схему и проверьте действие.",
                Miss::Terminal,
            )),
            Err(err) => return Err(err.into()),
            Ok(_) => None,
        },
    };
    let Some((reason, next, kind)) = evidence else {
        return Ok(None);
    };
    let reported = host.chat.missed_action_reported(target)?;
    if matches!(kind, Miss::Waiting) {
        *receipt = Some(DecisionReceipt::Delayed);
    }
    let mark_failed = matches!(kind, Miss::Terminal) && receipt.is_none();
    if reported && !matches!(kind, Miss::Terminal) {
        return Ok(None);
    }
    let message = host.chat.get(link)?.ok_or("missing approval message")?;
    let card = &message
        .body
        .pages()
        .iter()
        .find(|p| p.id == page)
        .ok_or("missing approval page")?
        .card;
    let mut action = card
        .question
        .iter()
        .map(|part| match part {
            TextPart::Text { text } => text.as_str(),
            TextPart::Entity { label, .. } | TextPart::Mail { label, .. } => label.as_str(),
        })
        .collect::<String>();
    action.truncate(action.trim_end().trim_end_matches('?').len());
    // A generic notification title does not distinguish two scheduled publications.
    if let Some(draft) = &card.draft
        && draft
            .caption
            .iter()
            .all(|part| matches!(part, TextPart::Text { text } if text.is_empty()))
        && let Some(subject) = subline(&draft.text)
    {
        action.push_str(" · ");
        action.push_str(&subject);
    }
    if mark_failed {
        *receipt = Some(DecisionReceipt::Failed {
            action: action.clone(),
        });
    }
    let lead = card
        .yes_not_done
        .clone()
        .unwrap_or_else(|| format!("Ещё не выполнил действие «{action}»"));
    let text = format!("{lead}: {reason}. {next}");
    if reported {
        host.chat.update_missed_action(target, &text)?;
        return Ok(None);
    }
    Ok(Some((target, text)))
}

enum Miss {
    Waiting,
    Terminal,
}

async fn exact_receipt(
    host: &UserHost,
    result: &ApprovalResult,
) -> Result<Option<DecisionReceipt>> {
    let request = &result.request;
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
            yes_not_done: None,
            no_not_done: None,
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
                    yes_not_done: None,
                    no_not_done: None,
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
                    yes_not_done: None,
                    no_not_done: None,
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

#[cfg(test)]
mod delay_tests {
    use super::*;
    use crate::{NoModel, UserStorage, web};
    use cynosure_contract::{
        channel::RunId,
        clock::Clock,
        flow::{Flow, Node, Trigger},
        plugin::NodeKey,
    };
    use cynosure_flow_executor::Start;
    use std::sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    };

    #[derive(Default)]
    struct ClockControl(AtomicI64);
    impl Clock for ClockControl {
        fn now_ms(&self) -> i64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overdue_approvals_report_once_together_and_later_finish_on_the_card() -> Result<()> {
        std::fs::create_dir_all("tmp")?;
        let dir = tempfile::tempdir_in("tmp")?;
        let clock = Arc::new(ClockControl::default());
        let storage = UserStorage::new(dir.path().join("delay.sqlite"), clock.clone())?;
        let host = UserHost::open_meeting_protocol(
            &storage,
            Arc::new(NoModel),
            crate::meeting_protocol::Options { worker: None },
        )?;
        let runs = [
            RunId("delayed-success".into()),
            RunId("delayed-failure".into()),
            RunId("finished-before-projection".into()),
            RunId("queued-service-confirmation".into()),
        ];
        for run in &runs {
            host.start(
                run.clone(),
                Flow {
                    title: None,
                    trigger: Trigger::Manual,
                    entry: "notice".into(),
                    nodes: [(
                        "notice".into(),
                        Node::Plugin {
                            node: if run == &runs[3] {
                                crate::meeting_protocol::mail_node()
                            } else {
                                NodeKey {
                                    plugin: "web".into(),
                                    name: "notify".into(),
                                }
                            },
                            add_approval: true,
                            overrides: vec![],
                        },
                    )]
                    .into(),
                    control_edges: Default::default(),
                    data_edges: vec![],
                    titles: Default::default(),
                },
                Start::Manual([("message".into(), Value::Text(run.0.clone()))].into()),
            )
            .await?;
            host.poll_run(run).await?;
        }
        reconcile(&host).await?;
        let pending = host.chat.history(None, 20)?.messages;
        assert_eq!(pending.len(), 4);
        for message in pending {
            let page = &message.body.pages()[0];
            web::check_chat_decision(
                web::MockUser::new("synthetic-delay".into(), host.clone()),
                ChatDecision {
                    target: ChatPageRevision {
                        message: message.id,
                        page: page.id,
                        revision: page.revision,
                    },
                    answer: ChatAnswer::Yes,
                },
            )
            .await?;
        }
        let service = || -> Result<Vec<ChatMessage>> {
            Ok(host
                .chat
                .history(None, 20)?
                .messages
                .into_iter()
                .filter(|message| matches!(message.body, ChatBody::Service { .. }))
                .collect())
        };
        clock.0.store(299_999, Ordering::SeqCst);
        reconcile(&host).await?;
        assert!(service()?.is_empty());
        clock.0.store(300_000, Ordering::SeqCst);
        for run in &runs[..2] {
            host.poll_run(run).await?;
        }
        reconcile(&host).await?;
        assert!(service()?.is_empty());
        clock.0.store(301_001, Ordering::SeqCst);
        reconcile(&host).await?;
        assert!(service()?.is_empty());
        // This action is released and confirmed five seconds after its due time.
        clock.0.store(305_000, Ordering::SeqCst);
        host.poll_run(&runs[2]).await?;
        host.poll_run(&runs[3]).await?;
        let Status::AwaitingReply { request } = host.status(&runs[3]).await? else {
            panic!("the simulated external adapter should be awaiting a reply");
        };
        host.journal
            .append(
                StreamKey {
                    plugin: request.node.plugin.clone(),
                    direction: Direction::Inbound,
                },
                Payload::Result {
                    invocation: request.invocation.clone(),
                    outcome: NodeOutcome::Succeeded {
                        outputs: [("outcome".into(), Value::Text("fixture success".into()))].into(),
                    },
                },
            )
            .await?;
        let commands = host.web.read_after(0, 20).await?;
        assert_eq!(commands.len(), 3);
        let fast = commands
            .iter()
            .find(|cmd| cmd.invocation().run == runs[2])
            .unwrap();
        publish(&host, fast).await?;
        host.web
            .reply(
                fast,
                NodeOutcome::Succeeded {
                    outputs: Default::default(),
                },
            )
            .await?;
        host.poll_run(&runs[2]).await?;
        let failed = commands
            .iter()
            .find(|cmd| cmd.invocation().run == runs[1])
            .unwrap();
        host.web
            .reply(
                failed,
                NodeOutcome::Failed {
                    message: "fixture adapter failure".into(),
                },
            )
            .await?;
        host.poll_run_batched(&runs[1]).await?;
        let report_after = 300_000 + host.missed_action_grace_ms;
        clock.0.store(report_after - 1, Ordering::SeqCst);
        reconcile(&host).await?;
        assert!(service()?.is_empty());
        clock.0.store(report_after, Ordering::SeqCst);
        reconcile(&host).await?;
        let notices = service()?;
        // The external adapter's reply was journaled during grace but the
        // executor still hasn't applied the confirmation.
        assert!(matches!(
            host.status(&runs[3]).await?,
            Status::AwaitingReply { .. }
        ));
        assert!(
            host.executor
                .approval_result(&request.invocation)
                .await?
                .is_none()
        );
        assert_eq!(notices.len(), 1);
        assert!(notices[0].reply_to.is_none());
        let ChatBody::Service { text } = &notices[0].body else {
            unreachable!()
        };
        let wire = serde_json::to_string(text)?;
        assert!(
            wire.contains("Ещё не выполнил действие")
                && wire.contains(
                    "delayed-success»: ещё жду ответа сервиса. Сделаю, как только он ответит."
                )
        );
        assert!(wire.contains("delayed-failure") && wire.contains("сервис сообщил, что не смог"));
        assert!(!wire.contains("finished-before-projection"));
        assert!(!wire.contains("Симулировать рассылку протокола"));
        host.poll_run_batched(&runs[3]).await?;
        assert!(
            host.executor
                .approval_result(&request.invocation)
                .await?
                .unwrap()
                .succeeded
        );
        let fast_receipt = host
            .executor
            .approval_result(fast.invocation())
            .await?
            .expect("success was durably recorded within the notice grace");
        assert_eq!(fast_receipt.observed_at_ms, 305_000);
        assert!(fast_receipt.succeeded);
        assert!(!wire.contains("fixture adapter failure"));
        let cards = host.chat.history(None, 20)?.messages;
        let receipts = cards
            .iter()
            .flat_map(|message| message.body.pages())
            .filter_map(|page| page.receipt.as_ref())
            .collect::<Vec<_>>();
        assert!(
            receipts
                .iter()
                .any(|r| matches!(r, DecisionReceipt::Delayed))
        );
        assert!(
            receipts
                .iter()
                .any(|r| matches!(r, DecisionReceipt::Failed { .. }))
        );
        let good = commands
            .iter()
            .find(|cmd| cmd.invocation().run == runs[0])
            .unwrap();
        publish(&host, good).await?;
        host.web
            .reply(
                good,
                NodeOutcome::Succeeded {
                    outputs: Default::default(),
                },
            )
            .await?;
        host.poll_run_batched(&runs[0]).await?;
        reconcile(&host).await?;
        reconcile(&host).await?;
        assert_eq!(service()?.len(), 1);
        let cards = host.chat.history(None, 20)?.messages;
        assert!(
            cards
                .iter()
                .flat_map(|m| m.body.pages())
                .any(|page| matches!(page.receipt, Some(DecisionReceipt::Completed { .. })))
        );
        assert!(
            !cards
                .iter()
                .flat_map(|m| m.body.pages())
                .any(|page| matches!(page.receipt, Some(DecisionReceipt::Delayed)))
        );
        Ok(())
    }
}
