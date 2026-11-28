//! Browser-test fixture. Always creates a fresh, disposable synthetic database.
use std::{net::Ipv4Addr, path::PathBuf, sync::Arc, time::Duration};

use std::sync::atomic::{AtomicI64, Ordering};

use cynosure_app::{DemoClock, MockUser, Result, UserHost, UserStorage, router};
use cynosure_contract::{
    approval::CapabilityApproval,
    channel::{NodeOutcome, RunId},
    clock::Clock,
    flow::{ControlEdge, ControlRoute, DataEdge, Flow, Node, PortRef, Trigger},
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    slot::{Slot, SlotChange, SlotWriteSpec},
    types::{Bindings, Type, Value},
};
use cynosure_flow_executor::Start;
use cynosure_memory_store::ChoiceKind;
use tokio::net::TcpListener;

const OLD: &str = "directory@example.invalid";
const NEW: &str = "night-shift@example.invalid";
const DIRECTORY: &str = "demo/directory#1";
const HANDOFF: &str = "demo/handoff#2";

fn contact(email: &str) -> Bindings {
    [("email".into(), Value::Text(email.into()))].into()
}

struct FixtureClock(AtomicI64);

impl Clock for FixtureClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let port = std::env::args()
        .nth(1)
        .map(|port| port.parse())
        .transpose()?
        .unwrap_or(0);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()?;
    let scratch = root.join("tmp");
    std::fs::create_dir_all(&scratch)?;
    let temp = tempfile::Builder::new()
        .prefix("synthetic-web-")
        .tempdir_in(scratch)?;
    let start = DemoClock::fixed_rfc3339("2026-12-08T12:00:00+03:00")?.now_ms();
    let clock = Arc::new(FixtureClock(AtomicI64::new(start)));
    let storage = UserStorage::new(temp.path().join("demo.sqlite"), clock.clone())?
        .with_timed_notice_fixture();
    #[cfg(unix)]
    let storage = storage.with_assistant_profile(&fixture_git()?)?;
    let store = storage.open_memory()?;
    store.put_source(
        DIRECTORY,
        "Синтетический справочник: обсерватория «Астра», общий адрес команды.",
    )?;
    store.put_source(HANDOFF, "Синтетическая запись передачи смены.\nОбсерватория «Астра»: новый адрес для ночной смены — night-shift@example.invalid.")?;
    let entity = store.reserve_entity("synthetic-web", "observatory")?;
    store.apply_trusted_slot(
        DIRECTORY,
        SlotChange::Set {
            entity: entity.clone(),
            name: "corporate".try_into()?,
            slot: Slot {
                type_id: "Contact".into(),
                value: Value::Record(contact(OLD)),
            },
        },
    )?;
    let proposals = store.proposal_writer()?;
    let curator = store.curator()?;
    let approved = store.reserve_entity("synthetic-web", "operations-tag")?;
    proposals.propose_tag(DIRECTORY, &approved, "Дежурство")?;
    let question = store.reader().open_questions(0, 1)?.remove(0);
    let choice = question
        .choices
        .iter()
        .find(|c| c.kind() == ChoiceKind::ApproveTag)
        .unwrap();
    curator.decide(DIRECTORY, choice)?;
    proposals.associate(DIRECTORY, &entity, &approved)?;
    let proposed = store.reserve_entity("synthetic-web", "night-shift-tag")?;
    proposals.propose_tag(HANDOFF, &proposed, "Ночная смена")?;
    proposals.associate(HANDOFF, &entity, &proposed)?;

    let prepare = NodeKey {
        plugin: "synthetic-fixture".into(),
        name: "prepare".into(),
    };
    let spec = SlotWriteSpec::Set {
        name: "corporate".try_into()?,
        type_id: "Contact".into(),
    };
    let mut outputs = cynosure_base_types::ComponentCatalog::starter().slot_write_inputs(&spec)?;
    outputs.insert("message".into(), Type::Text);
    outputs.insert("respond_by".into(), Type::Time);
    let mut endpoint = None;
    let host = UserHost::open(&storage, Arc::new(FixtureThink), |channels| {
        endpoint = Some(channels.register(
            PluginRegistration {
                plugin: prepare.plugin.clone(),
                nodes: vec![NodeRegistration {
                    key: prepare.clone(),
                    inputs: Default::default(),
                    outputs,
                    slot_requirements: vec![],
                    approval: CapabilityApproval::NotRequired,
                }],
                events: Default::default(),
            },
            "synthetic-fixture/dispatch",
        )?);
        Ok(())
    })?;
    let mut bindings: Bindings = [
        (
            "message".into(),
            Value::Text(format!(
                "Согласовать обновление контакта обсерватории «Астра»: {NEW}"
            )),
        ),
        (
            "respond_by".into(),
            Value::Time("2026-12-08T12:01:00+03:00".into()),
        ),
        ("entity".into(), Value::EntityRef(entity)),
        ("source".into(), Value::Text(HANDOFF.into())),
        ("value".into(), Value::Record(contact(NEW))),
    ]
    .into();
    let endpoint = endpoint.unwrap();
    let worker = host.clone();
    tokio::spawn(async move { worker.drive().await });
    host.start(
        RunId("synthetic-contact-review".into()),
        Flow {
            title: None,
            trigger: Trigger::Manual,
            entry: "prepare".into(),
            nodes: [
                (
                    "prepare".into(),
                    Node::Plugin {
                        node: prepare,
                        add_approval: false,
                        overrides: vec![],
                    },
                ),
                (
                    "notice".into(),
                    Node::Plugin {
                        node: NodeKey {
                            plugin: "web".into(),
                            name: "fixture_timed_notice".into(),
                        },
                        add_approval: false,
                        overrides: vec![],
                    },
                ),
                ("write".into(), Node::SlotWrite { spec }),
            ]
            .into(),
            control_edges: [
                (
                    "show".into(),
                    ControlEdge {
                        from: "prepare".into(),
                        to: "notice".into(),
                        route: ControlRoute::Next,
                    },
                ),
                (
                    "save".into(),
                    ControlEdge {
                        from: "notice".into(),
                        to: "write".into(),
                        route: ControlRoute::Next,
                    },
                ),
            ]
            .into(),
            data_edges: [
                ("notice", "message"),
                ("notice", "respond_by"),
                ("write", "entity"),
                ("write", "source"),
                ("write", "value"),
            ]
            .into_iter()
            .map(|(node, port)| DataEdge {
                from: PortRef {
                    node: "prepare".into(),
                    port: port.into(),
                },
                to: PortRef {
                    node: node.into(),
                    port: port.into(),
                },
                on: None,
            })
            .collect(),
            titles: Default::default(),
        },
        Start::Manual(Bindings::new()),
    )
    .await?;
    let prepare_task = async move {
        let cursor = endpoint.cursor().await?;
        loop {
            if let Some(command) = endpoint.read_after(cursor, 1).await?.first() {
                endpoint
                    .reply(
                        command,
                        NodeOutcome::Succeeded {
                            outputs: std::mem::take(&mut bindings),
                        },
                    )
                    .await?;
                endpoint.acknowledge(cursor, command.sequence()).await?;
                return Ok::<(), Box<dyn std::error::Error + Send + Sync>>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    let replies = host.clone();
    tokio::spawn(async move { replies.drive_chat_replies().await });
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    println!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        prepare_task.await.expect("seed fixture");
    });
    axum::serve(
        listener,
        router(
            MockUser::new("synthetic-web".into(), host),
            root.join("web/dist"),
        )
        .route(
            "/_fixture/before-grace-deadline",
            axum::routing::post({
                let clock = clock.clone();
                move || async move {
                    clock.0.fetch_max(start + 59_999, Ordering::SeqCst);
                    axum::http::StatusCode::NO_CONTENT
                }
            }),
        )
        .route(
            "/_fixture/advance-grace",
            axum::routing::post(move || async move {
                clock.0.fetch_max(start + 120_000, Ordering::SeqCst);
                axum::http::StatusCode::NO_CONTENT
            }),
        ),
    )
    .await?;
    Ok(())
}

// Offline model substitute. Scripted intents stop at the same typed Think boundary
// used by chat and exercise the real repo and receipt paths.
struct FixtureThink;
impl cynosure_contract::think::Think for FixtureThink {
    fn think(
        &self,
        request: cynosure_contract::think::ThinkRequest,
    ) -> cynosure_contract::ContractFuture<'_, cynosure_contract::types::Value> {
        use cynosure_contract::types::Value;
        Box::pin(async move {
            let (kind, value) = match request.inputs.get("message") {
                Some(Value::Text(text)) if text.trim().eq_ignore_ascii_case("отвечай списками") => {
                    ("learn", "Отвечать списками")
                }
                _ => ("text", "Это ответ синтетического ассистента."),
            };
            Ok(Value::Record(
                [
                    ("kind".into(), Value::Text(kind.into())),
                    ("value".into(), Value::Text(value.into())),
                ]
                .into(),
            ))
        })
    }
}

#[cfg(unix)]
fn fixture_git() -> Result<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_absolute() && path.is_file())
        .ok_or_else(|| "offline fixture requires Git on PATH".into())
}
