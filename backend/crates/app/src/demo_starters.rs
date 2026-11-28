use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use cynosure_contract::{
    approval::CapabilityApproval,
    channel::NodeOutcome,
    chat::plain,
    flow::{Flow, Node, Trigger},
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    types::{Bindings, EntityId, Type, Value},
};
use cynosure_flow_executor::{
    Status,
    checker::{Capability, Effect, Registry},
};
use cynosure_plugin_channels::{Channels, PluginEndpoint, ReceivedCommand};
use rusqlite::{Connection, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use crate::{
    Result, UserHost, UserStorage, assignment_followup,
    assistant_work::{WorkEvidence, WorkPerson, receipts},
    authored_workflows::{AuthoredWorkflows, WorkflowSnapshot, WorkflowVersion, WorkflowVersions},
    mail, morning_digest, scheduler,
};

pub(crate) const ACTOR: &str = "regular-day-demo";
const PLUGIN: &str = "demo-mail-starters";
const TRIAGE: &str = "mail-triage";
const MOVE: &str = "internal-meeting-moves";
const APPLY: &str = "apply";
const DIGEST: &str = "morning-digest";
pub(crate) const DEADLINES: &str = "deadline-control";
const ZONE: &str = "Europe/Moscow";
const SCHEDULES: [(&str, &str, &str); 2] = [
    (DIGEST, morning_digest::EVENT, "0 8 10 12 *"),
    (DEADLINES, assignment_followup::EVENT, "0 9 * * *"),
];
const LABEL: &str = "Разбор почты";

pub(crate) enum MailEffect {
    Archive,
    Move {
        meeting: EntityId,
        requested: String,
    },
    Status(String),
}

struct Versions(BTreeMap<String, WorkflowSnapshot>);

impl WorkflowVersions for Versions {
    fn exact(&self, version: &WorkflowVersion) -> Result<Option<WorkflowSnapshot>> {
        Ok(self
            .0
            .get(&version.name)
            .filter(|snapshot| &snapshot.version == version)
            .cloned())
    }
}

fn key(name: &str) -> NodeKey {
    NodeKey {
        plugin: PLUGIN.into(),
        name: name.into(),
    }
}

fn mail_flow(name: &str, label: &str) -> Flow {
    Flow {
        title: None,
        trigger: Trigger::PluginEvent {
            plugin: mail::PLUGIN.into(),
            event: mail::RECEIVED.into(),
        },
        entry: APPLY.into(),
        nodes: [(
            APPLY.into(),
            Node::Plugin {
                node: key(name),
                add_approval: false,
                overrides: vec![],
            },
        )]
        .into(),
        control_edges: Default::default(),
        data_edges: vec![],
        titles: [(APPLY.into(), label.into())].into(),
    }
}

fn versions() -> Result<Versions> {
    let mut snapshots = BTreeMap::new();
    let schedules = SCHEDULES.map(|(name, _, _)| {
        let mut flow = assignment_followup::create_schedule_flow();
        flow.titles.insert(
            flow.entry.clone(),
            if name == DIGEST {
                "Настраиваю утреннюю сводку".into()
            } else {
                "Настраиваю проверку сроков".into()
            },
        );
        (name, flow)
    });
    let mail = [
        (TRIAGE, mail_flow(TRIAGE, LABEL)),
        (MOVE, mail_flow(MOVE, "Перенос внутренних встреч")),
    ];
    for (name, flow) in mail.into_iter().chain(schedules) {
        let document = serde_json::to_string(&flow)?;
        let version = WorkflowVersion {
            name: name.into(),
            commit: format!("{:x}", Sha256::digest(document.as_bytes())),
        };
        snapshots.insert(name.into(), WorkflowSnapshot { version, document });
    }
    Ok(Versions(snapshots))
}

pub(crate) fn is_regular_day(db: &std::path::Path) -> Result<bool> {
    let conn =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let exists: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name='authored_activation' AND type='table')",
        [],
        |row| row.get(0),
    )?;
    Ok(exists
        && conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM authored_activation WHERE actor=?1)",
            [ACTOR],
            |row| row.get(0),
        )?)
}

pub(crate) fn stable_id(namespace: &str, key: &str) -> uuid::Uuid {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(b"cynosure-regular-day-v1");
    hash.update((namespace.len() as u64).to_be_bytes());
    hash.update(namespace);
    hash.update(key);
    let digest = hash.finalize();
    uuid::Builder::from_custom_bytes(digest[..16].try_into().expect("16 digest bytes")).into_uuid()
}

pub(crate) fn configure(storage: UserStorage) -> Result<UserStorage> {
    configure_jury(storage, Path::new("/usr/bin/git"))
}

#[cfg(unix)]
pub(crate) fn configure_jury(mut storage: UserStorage, git: &Path) -> Result<UserStorage> {
    storage.demo_starters = true;
    let file = storage
        .path
        .file_name()
        .ok_or("missing database name")?
        .to_owned();
    storage.path = storage
        .path
        .parent()
        .ok_or("missing database directory")?
        .canonicalize()?
        .join(file);
    let repo = Arc::new(storage.open_workflow_repo(git)?);
    let storage = storage
        .with_calendar_reschedule()
        .with_scheduler(scheduler::Config::new(
            ZONE,
            SCHEDULES
                .into_iter()
                .map(|(_, event, _)| (event.into(), None))
                .collect(),
        )?);
    let review = || Registry {
        capabilities: [
            key(TRIAGE),
            key(MOVE),
            key(DEADLINES),
            morning_digest::collect_registration().key,
            morning_digest::widget_registration().key,
        ]
        .into_iter()
        .map(|key| {
            (
                key,
                Capability {
                    effect: Effect::Ordinary,
                    approval_supported: false,
                    slot_command_supported: false,
                    wait: None,
                },
            )
        })
        .collect(),
        ..Registry::default()
    };
    let workflows = AuthoredWorkflows::new(ACTOR.into(), Arc::new(versions()?), move |_| review())
        .with_baseline_review(review)
        .with_chat_repo(repo.clone());
    let mut storage = storage.with_authored_workflows(workflows);
    storage.preference_repo = Some(repo);
    Ok(storage)
}

#[cfg(not(unix))]
pub(crate) fn configure_jury(_: UserStorage, _: &Path) -> Result<UserStorage> {
    Err("regular-day demo requires Unix for its private workflow store".into())
}

#[cfg(unix)]
pub(crate) fn seed(host: &UserHost, path: &Path) -> Result<()> {
    use rusqlite::OptionalExtension;
    let installed = host
        .authored_workflows
        .as_ref()
        .ok_or("missing predefined workflows")?;
    let db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(5))?;
    for (name, legacy) in versions()?.0 {
        if let Some(current) = host.chat.latest_scenario_snapshot(ACTOR, &name)?
            && current.version != legacy.version
        {
            if installed.exact(&current.version)? != current {
                return Err(crate::authored_workflows::WorkflowError::ChangedSnapshot.into());
            }
            continue;
        }
        let mut flow: Flow = serde_json::from_str(&legacy.document)?;
        let mut retired = None;
        if let Some((_, event, default)) = SCHEDULES.iter().find(|(key, _, _)| *key == name) {
            let old: Option<(String, String, Option<i64>)> = db
                .query_row(
                    "SELECT expression,time_zone,last_ms FROM scheduler_schedules
                 WHERE event=?1 ORDER BY last_ms DESC,id LIMIT 1",
                    [event],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let (expression, time_zone, last) =
                old.unwrap_or_else(|| ((*default).into(), ZONE.into(), None));
            flow = if name == DIGEST {
                morning_digest::flow()
            } else {
                mail_flow(DEADLINES, "Проверяю поручения и сроки")
            };
            flow.trigger = Trigger::Schedule {
                expression,
                time_zone,
            };
            retired = Some((*event, last));
        }
        let document = serde_json::to_string_pretty(&flow)? + "\n";
        let commit =
            installed
                .repo()?
                .seed(&name.parse()?, &document, &installed.registry(None))?;
        let snapshot = WorkflowSnapshot {
            version: WorkflowVersion {
                name,
                commit: commit.to_string(),
            },
            document,
        };
        let checked = installed.check(&snapshot)?;
        host.executor.validate_flow(checked.flow)?;
        host.chat.install_predefined_workflow(
            ACTOR,
            host.clock.now_ms(),
            &legacy.version,
            &snapshot,
            &flow.trigger,
            retired,
        )?;
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn seed(_: &UserHost, _: &Path) -> Result<()> {
    Err("regular-day demo requires Unix for its private workflow store".into())
}

pub(crate) async fn drain(host: &UserHost) -> Result<()> {
    host.tick_scheduler().await?;
    host.dispatch_authored_events().await?;
    host.dispatch_authored_schedules().await?;
    for run in host.executor.runs().await? {
        if !run.0.starts_with("scheduler/triggers:")
            && !host
                .authored_run_version(&run)
                .await?
                .is_some_and(|version| matches!(version.name.as_str(), TRIAGE | MOVE | DEADLINES))
        {
            continue;
        }
        for _ in 0..8 {
            if matches!(host.status(&run).await?, Status::Completed { .. }) {
                break;
            }
            host.poll_run_batched(&run).await?;
            host.dispatch_triage().await?;
        }
        if !matches!(host.status(&run).await?, Status::Completed { .. }) {
            return Err("mail starter failed to settle".into());
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn trial_stubs() -> std::collections::HashMap<NodeKey, crate::workflow_try::Simulation> {
    use crate::workflow_try::{Simulated, Simulation};
    [
        (
            key(TRIAGE),
            (|_| Simulated::Reply(Bindings::new())) as Simulation,
        ),
        (
            key(MOVE),
            (|_| Simulated::Reply(Bindings::new())) as Simulation,
        ),
        (
            key(DEADLINES),
            (|_| Simulated::Reply([("overdue".into(), Value::Number(0.into()))].into()))
                as Simulation,
        ),
    ]
    .into()
}

pub(crate) struct Installed {
    endpoint: PluginEndpoint,
    db: Mutex<Connection>,
}

impl Installed {
    pub(crate) fn register(path: &Path, channels: &mut Channels) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS demo_simulated_mail_effect (
            source TEXT PRIMARY KEY,
            disposition TEXT NOT NULL CHECK (disposition IN ('archived', 'status_collected', 'meeting_moved')),
            receipt TEXT NOT NULL
        ) STRICT;")?;
        let endpoint = channels.register(
            PluginRegistration {
                plugin: PLUGIN.into(),
                events: Default::default(),
                nodes: [TRIAGE, MOVE, DEADLINES]
                    .into_iter()
                    .map(|name| NodeRegistration {
                        key: key(name),
                        inputs: [(
                            "event".into(),
                            if name == DEADLINES {
                                Type::Record(
                                    [
                                        ("schedule_id".into(), Type::Text),
                                        ("scheduled_at".into(), Type::Time),
                                    ]
                                    .into(),
                                )
                            } else {
                                mail::received_schema()
                            },
                        )]
                        .into(),
                        outputs: if name == DEADLINES {
                            [("overdue".into(), Type::Number)].into()
                        } else {
                            Default::default()
                        },
                        slot_requirements: vec![],
                        approval: CapabilityApproval::NotRequired,
                    })
                    .collect(),
            },
            "demo-mail-starters/dispatch",
        )?;
        Ok(Self {
            db: Mutex::new(db),
            endpoint,
        })
    }

    pub(crate) async fn dispatch(&self, host: &UserHost) -> Result<()> {
        let mut cursor = self.endpoint.cursor().await?;
        for command in self.endpoint.read_after(cursor, 32).await? {
            let outputs = if command.node() == DEADLINES {
                let Value::Record(event) = &command.inputs()["event"] else {
                    return Err("invalid deadline occurrence".into());
                };
                let Value::Time(at) = &event["scheduled_at"] else {
                    return Err("missing deadline occurrence time".into());
                };
                [(
                    "overdue".into(),
                    Value::Number(assignment_followup::deadline_count(host, at)?.into()),
                )]
                .into()
            } else {
                self.apply(host, &command).await?;
                Bindings::new()
            };
            let mut db = self.db.lock().expect("demo starter database lock");
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            self.endpoint
                .reply_in(&tx, &command, NodeOutcome::Succeeded { outputs })?;
            if !self
                .endpoint
                .acknowledge_in(&tx, cursor, command.sequence())?
            {
                return Err("mail starter lost its cursor".into());
            }
            tx.commit()?;
            cursor = command.sequence();
        }
        Ok(())
    }

    async fn apply(&self, host: &UserHost, command: &ReceivedCommand) -> Result<()> {
        let run = &command.invocation().run;
        let version = host
            .authored_run_version(run)
            .await?
            .ok_or("mail starter run has no accepted version")?;

        let Value::Record(event) = &command.inputs()["event"] else {
            return Err("mail starter requires an inbound mail event".into());
        };
        let text = |key| match event.get(key) {
            Some(Value::Text(value)) => Ok(value.as_str()),
            _ => Err("mail starter missing event field"),
        };
        let source = text("source")?;
        let ingestion = host
            .ingestion
            .as_ref()
            .ok_or("mail ingestion not installed")?;
        let Some(effect) = ingestion.starter_effect(source)? else {
            return Ok(());
        };
        if matches!(&effect, MailEffect::Move { .. }) != (command.node() == MOVE) {
            return Ok(());
        }
        let id = format!("{}/{source}", command.node());
        if receipts::already_recorded(host, &id).await? {
            return Ok(());
        }
        let person = || {
            WorkPerson::from_mailbox(
                &host.memory.reader(),
                text("from_email")?,
                text("from_name")?,
            )
        };
        let (action, reason, label, evidence) = match effect {
            MailEffect::Move { meeting, requested } => {
                let person = person()?;
                let calendar = host
                    .calendar
                    .as_ref()
                    .ok_or("local calendar is not installed")?;
                let Some(action) = calendar.simulate_participant_move(
                    host,
                    run,
                    &meeting,
                    &requested,
                    text("from_email")?,
                )?
                else {
                    return Ok(());
                };
                (
                    action,
                    "Перенос попросил участник внутренней встречи",
                    "Перенос внутренних встреч",
                    WorkEvidence::Mail {
                        person,
                        source: source.into(),
                    },
                )
            }
            MailEffect::Archive => (
                "Архивировал рассылку".into(),
                "Автоматическая рассылка не требует ответа",
                LABEL,
                WorkEvidence::Archive {
                    category: "Рассылки".into(),
                },
            ),
            MailEffect::Status(status) => (
                status,
                "Собрал статус из входящего письма",
                LABEL,
                WorkEvidence::Status { person: person()? },
            ),
        };
        let disposition = match &evidence {
            WorkEvidence::Archive { .. } => "archived",
            WorkEvidence::Status { .. } => "status_collected",
            WorkEvidence::Mail { .. } => "meeting_moved",
        };
        let receipt = receipts::CompletedEffect {
            id,
            completed_at_ms: host.clock.now_ms(),
            action: plain(action),
            reason: plain(reason),
            rule: receipts::RuleProvenance {
                id: version.name,
                revision: version.commit,
                label: label.into(),
            },
            evidence: Some(evidence),
        };
        let receipt = {
            let db = self.db.lock().expect("demo starter database lock");
            db.execute(
                "INSERT INTO demo_simulated_mail_effect VALUES (?1,?2,?3)
                 ON CONFLICT(source) DO NOTHING",
                params![source, disposition, serde_json::to_string(&receipt)?],
            )?;
            let stored: String = db.query_row(
                "SELECT receipt FROM demo_simulated_mail_effect WHERE source=?1",
                [source],
                |row| row.get(0),
            )?;
            serde_json::from_str::<receipts::CompletedEffect>(&stored)?
        };
        receipts::record_completed_effect(host, &receipt).await
    }
}
