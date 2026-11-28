//! Trusted composition for the loopback-only archive preview, not ordinary server startup.
mod reminder;

use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Timelike};
use chrono_tz::Tz;
use cynosure_contract::{
    channel::RunId,
    chat::{ChatAnswer, ChatBody, ChatLink, ChatMessage, DayEntry, DecisionState},
    clock::Clock,
    flow::{Flow, Node, Trigger},
    types::Value,
};
use cynosure_flow_executor::{Start, Status};
use cynosure_memory_store::MemoryReader;
use serde::Deserialize;

use crate::{
    MockUser, Result, UserHost, UserStorage, api::MessageDraft, assignment_followup, demo_import,
    router, web_ask,
};

struct ReplayClock(AtomicI64);
impl Clock for ReplayClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}
impl ReplayClock {
    fn set(&self, at: i64) {
        self.0.store(at, Ordering::Relaxed);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scenario {
    time_zone: String,
    morning: String,
    reviews: [Review; 2],
    #[serde(default)]
    todos: Vec<crate::todo::Candidate>,
    todo_cap: Option<u32>,
    #[serde(default)]
    todo_monday: bool,
    opt_in_local_reminder: Option<reminder::OptIn>,
    plan_local_check: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    mail_source: String,
    reply_text: String,
}

fn draft(reader: &MemoryReader, input: Review, at: i64) -> Result<MessageDraft> {
    #[derive(Deserialize)]
    struct Mail {
        from_name: String,
        from_email: String,
        subject: String,
        received: String,
    }
    if !input.mail_source.starts_with("demo:inbox.csv:") || input.reply_text.trim().is_empty() {
        return Err("reviews need an inbox source ID and nonempty operator draft".into());
    }
    let raw = reader
        .source(&input.mail_source)?
        .ok_or("review inbox source is not imported")?;
    // The importer interprets inbox timestamps in Moscow, independently of digest zone.
    // The archive's received timestamp uses a space rather than ISO 8601's T.
    let mail: Mail = serde_json::from_str(&raw).map_err(|_| "invalid imported inbox fields")?;
    let received = NaiveDateTime::parse_from_str(&mail.received, "%Y-%m-%d %H:%M")?;
    if local_time(chrono_tz::Europe::Moscow, received)? > at {
        return Err("review inbox source is newer than the staging clock".into());
    }
    Ok(MessageDraft {
        recipient: format!(
            "{} <{}> · {}",
            mail.from_name, mail.from_email, mail.subject
        ),
        text: input.reply_text,
    })
}

fn local_time(zone: Tz, time: NaiveDateTime) -> Result<i64> {
    Ok(zone
        .from_local_datetime(&time)
        .single()
        .ok_or("ambiguous or nonexistent local time")?
        .timestamp_millis())
}

async fn start_review(host: &UserHost, id: RunId, draft: MessageDraft) -> Result<()> {
    let node = web_ask::registration().key;
    let flow = Flow {
        title: None,
        trigger: Trigger::Manual,
        entry: "review".into(),
        nodes: [(
            "review".into(),
            Node::Plugin {
                node,
                add_approval: false,
                overrides: vec![],
            },
        )]
        .into(),
        control_edges: Default::default(),
        data_edges: vec![],
        titles: Default::default(),
    };
    host.start(
        id,
        flow,
        Start::Manual([("draft".into(), web_ask::draft_value(draft))].into()),
    )
    .await?;
    Ok(())
}

async fn wait<T>(
    host: &UserHost,
    mut condition: impl AsyncFnMut() -> Result<Option<T>>,
    failure: &'static str,
) -> Result<T> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        host.drive_once().await;
        if let Some(value) = condition().await? {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(failure.into());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn completed(host: &UserHost, id: &RunId) -> Result<bool> {
    match host.status(id).await? {
        Status::Completed { .. } => Ok(true),
        Status::Failed { .. } | Status::Denied => Err("preview flow did not complete".into()),
        _ => Ok(false),
    }
}

async fn scheduled_morning(host: &UserHost, date: NaiveDate) -> Result<ChatMessage> {
    wait(host, async || {
        Ok(host.chat.history(None, 8)?.messages.into_iter().find(|message| {
            matches!(&message.body, ChatBody::Morning { date: value, .. } if value == &date.to_string())
        }))
    }, "scheduled morning was not published").await
}

pub async fn run() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (archive, scenario, port) = match args.as_slice() {
        [mode, archive, scenario, port] if mode == "--offline" => {
            (archive, scenario, Some(port.parse::<u16>()?))
        }
        [mode, archive, scenario] if mode == "--check" => (archive, scenario, None),
        _ => {
            return Err(
                "expected --offline ARCHIVE SCENARIO PORT or --check ARCHIVE SCENARIO".into(),
            );
        }
    };
    let scenario: Scenario = serde_json::from_slice(&std::fs::read(scenario)?)
        .map_err(|_| "invalid private scenario JSON")?;
    let zone: Tz = scenario.time_zone.parse()?;
    let local: NaiveDateTime = scenario.morning.parse()?;
    let morning = local_time(zone, local)?;
    if local.second() != 0 || local.nanosecond() != 0 {
        return Err("morning must be on a whole minute".into());
    }
    if scenario.reviews[0].mail_source == scenario.reviews[1].mail_source {
        return Err("use two distinct imported inbox sources".into());
    }
    let automation = scenario.opt_in_local_reminder;
    let (baseline, reminder_at) = if let Some(config) = &automation {
        let previous_day = local.date().pred_opt().ok_or("no previous preview date")?;
        let baseline = local_time(zone, previous_day.and_time(local.time()))?;
        let at: NaiveDateTime = config.at.parse()?;
        let when = local_time(zone, at)?;
        if at.second() != 0 || at.nanosecond() != 0 || !(baseline < when && when < morning) {
            return Err(
                "reminder time must be a whole minute between the previous and target mornings"
                    .into(),
            );
        }
        (Some((previous_day, baseline)), Some(at))
    } else {
        (None, None)
    };
    let has_reminder = automation.is_some();
    let (scope, judge) = automation
        .map(reminder::OptIn::prepare)
        .transpose()?
        .unwrap_or_else(reminder::disabled);
    let scratch = Path::new("tmp");
    std::fs::create_dir_all(scratch)?;
    if std::fs::symlink_metadata(scratch)?.is_symlink() {
        return Err("preview requires a real tmp/ directory".into());
    }
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let temp = builder.prefix("chat-reference-").tempdir_in(scratch)?;
    let clock = Arc::new(ReplayClock(AtomicI64::new(
        baseline.map_or(morning, |(_, at)| at) - 60_000,
    )));
    let db = temp.path().join("preview.sqlite");
    let storage = UserStorage::new(&db, clock.clone())?;
    demo_import::import_with_storage(Path::new(archive), storage).await?;
    let storage = UserStorage::new(&db, clock.clone())?;
    // Offline: the stub model fills the summary; the live run is a separate opt-in.
    let storage = storage
        .with_todo_cap(scenario.todo_cap.unwrap_or(crate::todo::DEFAULT_CAP))
        .with_morning_model(Arc::new(crate::morning_digest::StubModel));
    let memory = storage.open_memory()?;
    let [one, two] = scenario.reviews;
    let drafts = [
        draft(&memory.reader(), one, morning - 1)?,
        draft(&memory.reader(), two, morning - 1)?,
    ];
    let host = assignment_followup::open_with_digest(storage, zone.name(), scope, judge, true)?;
    if scenario.todo_monday {
        use chrono::Datelike;
        let monday =
            local - chrono::Duration::days(i64::from(local.weekday().num_days_from_monday()));
        clock.set(local_time(zone, monday)? - 60_000);
        let schedule =
            crate::todo::create_monday_schedule(&host, local.minute(), local.hour()).await?;
        wait(
            &host,
            async || Ok(completed(&host, &schedule).await?.then_some(())),
            "todo Monday schedule creation timed out",
        )
        .await?;
    }
    clock.set(morning - 1);
    host.admit_todos(scenario.todos, zone)?;
    if scenario.todo_monday {
        host.tick_scheduler().await?;
    }
    clock.set(baseline.map_or(morning, |(_, at)| at) - 60_000);
    let cadence = format!("{} {} * * *", local.minute(), local.hour());
    let schedule = assignment_followup::create_digest_schedule(&host, cadence).await?;
    wait(
        &host,
        async || Ok(completed(&host, &schedule).await?.then_some(())),
        "digest schedule creation timed out",
    )
    .await?;

    if let (Some((date, baseline)), Some(at)) = (baseline, reminder_at) {
        clock.set(baseline);
        scheduled_morning(&host, date).await?;
        reminder::run(&host, &clock, zone, at).await?;
        // The earlier morning and rule change are real setup history, not the
        // first unread message the operator should land on.
        for message in host.chat.history(None, 8)?.messages {
            host.chat.read(message.id)?;
        }
    }
    clock.set(morning - 1);
    if let Some(at) = scenario.plan_local_check {
        let at: NaiveDateTime = at.parse()?;
        if at.date() != local.date()
            || at.second() != 0
            || at.nanosecond() != 0
            || local_time(zone, at)? <= morning
        {
            return Err(
                "planned assignment check must be on the preview day after the morning".into(),
            );
        }
        let cadence = format!(
            "{} {} {} {} *",
            at.minute(),
            at.hour(),
            chrono::Datelike::day(&at),
            chrono::Datelike::month(&at)
        );
        let plan = assignment_followup::create_schedule(&host, cadence).await?;
        wait(
            &host,
            async || Ok(completed(&host, &plan).await?.then_some(())),
            "planned assignment schedule was not created",
        )
        .await?;
    }

    let ids = [
        RunId("preview-review-1".into()),
        RunId("preview-review-2".into()),
    ];
    for (id, draft) in ids.iter().zip(drafts) {
        start_review(&host, id.clone(), draft).await?;
        wait(&host, async || {
            Ok(matches!(host.status(id).await?, Status::AwaitingReply { request } if request.node == web_ask::registration().key).then_some(()))
        }, "review was not awaiting a real web.ask reply").await?;
    }
    // Do not reconcile standalone decision messages between these asks and the
    // scheduled publication: each authority gets just one place in chat.
    clock.set(morning);
    let message = scheduled_morning(&host, local.date()).await?;
    let ChatBody::Morning {
        pages,
        day,
        done,
        day_groups,
        summary,
        ..
    } = &message.body
    else {
        unreachable!()
    };
    if summary.is_none() || day_groups.is_empty() {
        return Err("expected the agent's selection and a grouped day".into());
    }
    if pages.len() != 2
        || pages
            .iter()
            .any(|page| page.state != DecisionState::Pending)
    {
        return Err("expected two pending pages in one morning message".into());
    }
    let history = host.chat.history(None, 8)?;
    let unread: Vec<_> = history
        .messages
        .iter()
        .filter(|row| !row.read_by_user)
        .map(|row| row.id)
        .collect();
    if unread != [message.id] || history.pending_count != 2 {
        return Err("expected the composite morning to be the only unread message with both pending reviews".into());
    }
    if done.len() != usize::from(has_reminder)
        || host.chat.automation_links(message.id)? != if has_reminder { vec![0] } else { vec![] }
        || message.read_by_user
    {
        return Err("expected an unread morning with the requested local receipt state".into());
    }
    // The same checks the agent gets back; here they gate the dataset run.
    let reader = host.memory.reader();
    let mut checked = crate::widget_checks::message(&reader, &message.body)?;
    checked.extend(crate::widget_checks::todos(
        &reader,
        &host.todo.view(local.date())?,
    )?);
    // «Работа ассистента» as the morning shows it: everything done until now.
    let now = chrono::DateTime::from_timestamp_millis(host.clock.now_ms())
        .ok_or("preview clock out of range")?;
    let work = crate::assistant_work::report(&host, zone, local.date(), None, now).await?;
    checked.extend(crate::widget_checks::assistant_work(&reader, &work)?);
    for item in &checked {
        eprintln!("widget check: {item}");
    }
    if !checked.is_empty() {
        return Err("morning widget checks failed".into());
    }
    if let Some(port) = port {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        println!("http://{}", listener.local_addr()?);
        let app = router(
            MockUser::new("local".into(), host.clone()).with_time_zone(zone.name().into())?,
            PathBuf::from("web/dist"),
        );
        let driver = tokio::spawn(async move { host.drive().await });
        let result = axum::serve(listener, app).await;
        driver.abort();
        result?;
    } else {
        let meetings = day
            .iter()
            .filter(|entry| matches!(entry, DayEntry::Meeting { .. }))
            .count();
        let hour = |timestamp: &str| {
            DateTime::parse_from_rfc3339(timestamp).ok().map(|time| {
                let time = time.with_timezone(&zone);
                (time.hour(), time.minute())
            })
        };
        let gap = day.iter().any(|entry| matches!(entry, DayEntry::Free { start, end } if hour(start) == Some((13, 0)) && hour(end) == Some((15, 0))));
        if meetings != 5 || !gap {
            return Err("expected five imported meetings and a computed 13–15 gap".into());
        }
        check_decisions(&host, &ids, &message).await?;
        println!(
            "Morning verified: 2 pending reviews; 5 imported meetings; 13–15 free; approve and reject persisted; local receipts: {}.",
            done.len()
        );
    }
    Ok(())
}

async fn check_decisions(
    host: &Arc<UserHost>,
    ids: &[RunId; 2],
    message: &ChatMessage,
) -> Result<()> {
    let ChatBody::Morning { pages, .. } = &message.body else {
        unreachable!()
    };
    for (page, answer) in pages.iter().zip([ChatAnswer::Yes, ChatAnswer::No]) {
        crate::web::check_chat_decision(
            MockUser::new("local".into(), host.clone()),
            cynosure_contract::chat::ChatDecision {
                target: cynosure_contract::chat::ChatPageRevision {
                    message: message.id,
                    page: page.id,
                    revision: page.revision,
                },
                answer,
            },
        )
        .await
        .map_err(|_| "chat decision rejected")?;
    }
    wait(
        host,
        async || {
            Ok((completed(host, &ids[0]).await? && completed(host, &ids[1]).await?).then_some(()))
        },
        "decision runs did not complete",
    )
    .await?;
    let mut outcomes = Vec::new();
    for id in ids {
        if let Status::Completed { outputs } = host.status(id).await?
            && let Some(Value::Sum {
                variant,
                payload: None,
            }) = outputs.get("decision")
        {
            outcomes.push(variant.clone());
        }
    }
    outcomes.sort();
    if outcomes != ["approve", "reject"] {
        return Err("expected one real approve and one real reject flow result".into());
    }
    crate::chat::sync(host).await?;
    let target = ChatLink {
        message: message.id,
        page: None,
    };
    let current = host.chat.get(target)?.ok_or("morning not in chat")?;
    if !matches!(current.body, ChatBody::Morning { pages, .. } if pages[0].state == DecisionState::Approved && pages[1].state == DecisionState::Rejected)
    {
        return Err("expected persisted approved and rejected states in same morning".into());
    }
    Ok(())
}
