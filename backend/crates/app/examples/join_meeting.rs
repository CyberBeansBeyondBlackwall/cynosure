//! Local, approval-gated meeting worker and protocol review.
use std::{net::Ipv4Addr, path::PathBuf, sync::Arc, time::Duration};

use cynosure_app::{
    DemoClock, MockUser, Result, UserStorage,
    meeting_protocol::{self, DockerWorkerOptions, WorkerConfig},
    router,
};
use cynosure_contract::{
    channel::RunId,
    flow::{Flow, Node, Trigger},
    plugin::NodeKey,
    types::Value,
};
use cynosure_flow_executor::{Start, Status};
use cynosure_llm_client::ConfiguredThink;
use serde::Deserialize;
use tokio::net::TcpListener;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invitation {
    platform: String,
    link: String,
    title: String,
    start: String,
    end: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    const USAGE: &str = "Usage: just join-meeting PRIVATE_DIR SECCOMP.json [PORT] [--approve]";
    let mut args = std::env::args().skip(1);
    let private = PathBuf::from(args.next().ok_or(USAGE)?).canonicalize()?;
    let seccomp = PathBuf::from(args.next().ok_or(USAGE)?);
    let port = args.next().map(|p| p.parse()).transpose()?.unwrap_or(0);
    let approve = match args.next().as_deref() {
        None => false,
        Some("--approve") => true,
        _ => return Err(USAGE.into()),
    };
    if args.next().is_some() {
        return Err(USAGE.into());
    }
    let zone = std::env::var("CYNOSURE_USER_TIME_ZONE").unwrap_or_else(|_| "UTC".into());
    let worker = WorkerConfig::docker_with_options(
        &private,
        zone.parse()?,
        &seccomp,
        DockerWorkerOptions {
            openrouter_transcription: true,
            keep_audio: true,
        },
    )?;
    let invitation: Invitation =
        serde_json::from_slice(&std::fs::read(private.join("join.json"))?)?;
    let storage = UserStorage::new(private.join("meeting.sqlite"), Arc::new(DemoClock::System))?;
    let host = meeting_protocol::open_with_worker(
        &storage,
        Arc::new(ConfiguredThink::from_env()?),
        worker,
    )?;
    let flow = Flow {
        title: None,
        trigger: Trigger::Manual,
        entry: "join".into(),
        nodes: [(
            "join".into(),
            Node::Plugin {
                node: NodeKey {
                    plugin: "meeting".into(),
                    name: "join".into(),
                },
                add_approval: false,
                overrides: vec![],
            },
        )]
        .into(),
        control_edges: Default::default(),
        data_edges: vec![],
        titles: Default::default(),
    };
    let run = RunId("local-meeting-join".into());
    host.start(
        run.clone(),
        flow,
        Start::Manual(
            [
                ("platform".into(), Value::Text(invitation.platform)),
                ("link".into(), Value::Text(invitation.link)),
                ("title".into(), Value::Text(invitation.title)),
                ("start".into(), Value::Time(invitation.start)),
                ("end".into(), Value::Time(invitation.end)),
            ]
            .into(),
        ),
    )
    .await?;
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../web/dist");
    let user = MockUser::new("local-meeting-demo".into(), host.clone()).with_time_zone(zone)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let driver = tokio::spawn({
        let host = host.clone();
        async move { host.drive().await }
    });
    if approve {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match host.status(&run).await? {
                    Status::AwaitingApproval(request) => {
                        return meeting_protocol::approve_join(&host, &request).await;
                    }
                    Status::Failed { message } => return Err(message.into()),
                    _ => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        })
        .await??;
    }
    println!("http://{}", listener.local_addr()?);
    let result = axum::serve(listener, router(user, assets)).await;
    driver.abort();
    Ok(result?)
}
