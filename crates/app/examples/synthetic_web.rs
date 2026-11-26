//! Browser-test fixture. Always creates a fresh, disposable synthetic database.
use std::{net::Ipv4Addr, path::PathBuf, sync::Arc, time::Duration};

use cynosure_app::{DemoClock, MockUser, NoModel, Result, UserHost, UserStorage, router};
use cynosure_contract::{
    approval::CapabilityApproval,
    channel::{NodeOutcome, RunId},
    flow::{ControlEdge, ControlRoute, DataEdge, Flow, Node, PortRef, Trigger},
    memory::MemoryWriteSpec,
    plugin::{NodeKey, NodeRegistration, PluginRegistration},
    types::{Bindings, EntityId, Type, Value},
};
use cynosure_flow_executor::Start;
use cynosure_memory_store::{ChoiceKind, TrustedChange};
use tokio::net::TcpListener;

const ENTITY: &str = "demo/aster-observatory";
const OLD: &str = "directory@example.invalid";
const NEW: &str = "night-shift@example.invalid";
const DIRECTORY: &str = "demo/directory#1";
const HANDOFF: &str = "demo/handoff#2";

fn contact(email: &str) -> Bindings {
    [("email".into(), Value::Text(email.into()))].into()
}

#[tokio::main]
async fn main() -> Result<()> {
    let port = std::env::args()
        .nth(1)
        .map(|port| port.parse())
        .transpose()?
        .unwrap_or(0);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scratch = root.join("tmp");
    std::fs::create_dir_all(&scratch)?;
    let temp = tempfile::Builder::new()
        .prefix("synthetic-web-")
        .tempdir_in(scratch)?;
    let storage = UserStorage::new(
        temp.path().join("demo.sqlite"),
        Arc::new(DemoClock::fixed_rfc3339("2026-12-08T12:00:00+03:00")?),
    )?;
    let store = storage.open_memory()?;
    store.put_source(
        DIRECTORY,
        "Синтетический справочник: обсерватория «Астра», общий адрес команды.",
    )?;
    store.put_source(HANDOFF, "Синтетическая запись передачи смены.\nОбсерватория «Астра»: новый адрес для ночной смены — night-shift@example.invalid.")?;
    let entity = EntityId(ENTITY.into());
    store.apply_trusted(
        DIRECTORY,
        TrustedChange::Set {
            entity: entity.clone(),
            component: "Contact".into(),
            data: contact(OLD),
        },
    )?;
    let proposals = store.proposal_writer()?;
    let curator = store.curator()?;
    let approved = EntityId("demo/tag/operations".into());
    proposals.propose_tag(DIRECTORY, &approved, "Дежурство")?;
    let question = store.reader().open_questions(0, 1)?.remove(0);
    let choice = question
        .choices
        .iter()
        .find(|c| c.kind() == ChoiceKind::ApproveTag)
        .unwrap();
    curator.decide(DIRECTORY, choice)?;
    proposals.associate(DIRECTORY, &entity, &approved)?;
    let proposed = EntityId("demo/tag/night-shift".into());
    proposals.propose_tag(HANDOFF, &proposed, "Ночная смена")?;
    proposals.associate(HANDOFF, &entity, &proposed)?;

    let prepare = NodeKey {
        plugin: "synthetic-fixture".into(),
        name: "prepare".into(),
    };
    let spec = MemoryWriteSpec::Set {
        component: "Contact".into(),
        fields: [("email".into(), Type::Text)].into(),
    };
    let mut outputs = spec.inputs();
    outputs.insert("message".into(), Type::Text);
    let mut endpoint = None;
    let host = UserHost::open(&storage, Arc::new(NoModel), |channels| {
        endpoint = Some(channels.register(
            PluginRegistration {
                plugin: prepare.plugin.clone(),
                nodes: vec![NodeRegistration {
                    key: prepare.clone(),
                    inputs: Default::default(),
                    outputs,
                    component_requirements: vec![],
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
        ("entity".into(), Value::EntityRef(entity)),
        ("source".into(), Value::Text(HANDOFF.into())),
        ("fields".into(), Value::Record(contact(NEW))),
    ]
    .into();
    let endpoint = endpoint.unwrap();
    let worker = host.clone();
    tokio::spawn(async move { worker.drive().await });
    host.start(
        RunId("synthetic-contact-review".into()),
        Flow {
            trigger: Trigger::Manual,
            entry: "prepare".into(),
            nodes: [
                (
                    "prepare".into(),
                    Node::Plugin {
                        node: prepare,
                        add_approval: false,
                    },
                ),
                (
                    "notice".into(),
                    Node::Plugin {
                        node: NodeKey {
                            plugin: "web".into(),
                            name: "notify".into(),
                        },
                        add_approval: true,
                    },
                ),
                ("write".into(), Node::MemoryWrite { spec }),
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
                ("write", "entity"),
                ("write", "source"),
                ("write", "fields"),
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
        ),
    )
    .await?;
    Ok(())
}
