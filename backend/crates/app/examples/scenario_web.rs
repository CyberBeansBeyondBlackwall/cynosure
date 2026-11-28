//! Loopback-only, no-model browser fixture for the scenario timeline.
#[cfg(unix)]
#[tokio::main]
async fn main() -> cynosure_app::Result<()> {
    use std::{net::Ipv4Addr, path::PathBuf, sync::Arc};

    use cynosure_app::{
        DemoClock, MockUser, NoModel, UserHost, UserStorage,
        authored_workflows::WorkflowVersion,
        router,
        workflow_repo::{ChatChange, WriteOutcome, WriteRequest},
    };
    use cynosure_contract::{
        approval::CapabilityApproval,
        plugin::{NodeKey, NodeRegistration, PluginRegistration},
    };
    use cynosure_flow_executor::checker::{Capability, Effect};

    let port = std::env::args()
        .nth(1)
        .map(|p| p.parse())
        .transpose()?
        .unwrap_or(0);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let scratch = root.join("tmp");
    std::fs::create_dir_all(&scratch)?;
    let dir = tempfile::tempdir_in(scratch.canonicalize()?)?;
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|p| p.join("git"))
        .find(|p| p.is_absolute() && p.is_file())
        .ok_or("git not found")?;
    let key = NodeKey {
        plugin: "fixture".into(),
        name: "confirm".into(),
    };
    let clock = Arc::new(DemoClock::fixed_rfc3339("2026-12-10T15:52:00+03:00")?);
    let storage = UserStorage::new(dir.path().join("scenario.sqlite"), clock)?.with_workflow_repo(
        "scenario-web".into(),
        &git,
        [(
            key.clone(),
            Capability {
                effect: Effect::CustomerCommitment,
                approval_supported: true,
                slot_command_supported: false,
                wait: None,
            },
        )]
        .into(),
    )?;
    let host = UserHost::open(&storage, Arc::new(NoModel), |channels| {
        channels.register(
            PluginRegistration {
                plugin: key.plugin.clone(),
                nodes: vec![NodeRegistration {
                    key,
                    inputs: Default::default(),
                    outputs: Default::default(),
                    slot_requirements: vec![],
                    approval: CapabilityApproval::Required,
                }],
                events: Default::default(),
            },
            "scenario-fixture",
        )?;
        Ok(())
    })?;
    let document = serde_json::json!({
        "title": "Срок для клиента",
        "trigger": {"kind":"manual"}, "entry":"choose",
        "nodes": {
            "choose":{"kind":"think","spec":{"task":"Synthetic private prompt","inputs":{},"response":{"kind":"bool"}},"title":"Смотрю, ответил ли клиент"},
            "check":{"kind":"branch","title":"Клиент ответил?"},
            "classify":{"kind":"think","spec":{"task":"Synthetic classification prompt","inputs":{},"response":{"kind":"sum","data":{"confirm":null,"wait":null}}},"title":"Понимаю, согласен ли он"},
            "category":{"kind":"tag_branch","variants":{"confirm":null,"wait":null}},
            "confirm":{"kind":"plugin","node":{"plugin":"fixture","name":"confirm"},"add_approval":false,"title":"Подтверждаю клиенту срок"},
            "wait":{"kind":"timer","delay":{"amount":60,"unit":"seconds"}}
        },
        "control_edges": {
            "a":{"from":"choose","to":"check","route":"next"},
            "b":{"from":"check","to":"classify","route":"true"},
            "c":{"from":"check","to":"wait","route":"false"},
            "d":{"from":"wait","to":"choose","route":"next"},
            "e":{"from":"classify","to":"category","route":"next"},
            "f":{"from":"category","to":"confirm","route":{"tag":"confirm"}},
            "g":{"from":"category","to":"wait","route":{"tag":"wait"}}
        },
        "data_edges":[{"from":{"node":"choose","port":"result"},"to":{"node":"check","port":"condition"}},
            {"from":{"node":"classify","port":"result"},"to":{"node":"category","port":"condition"}}]
    });
    let name = "synthetic-confirm";
    let written = host.write_workflow(
        WriteRequest {
            name: name.parse()?,
            new_string: document.to_string(),
            old_string: None,
        },
        &ChatChange::from_trusted_chat("fixture:1", "Synthetic scenario")?,
    )?;
    let WriteOutcome::Checked { commit, .. } = written else {
        return Err(format!("invalid fixture: {written:?}").into());
    };
    host.propose_workflow(
        WorkflowVersion {
            name: name.into(),
            commit: commit.to_string(),
        },
        None,
    )
    .await?;
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    println!("http://{}", listener.local_addr()?);
    axum::serve(
        listener,
        router(
            MockUser::new("scenario-web".into(), host),
            root.join("web/dist"),
        ),
    )
    .await?;
    Ok(())
}

#[cfg(not(unix))]
fn main() {}
