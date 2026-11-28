//! Local dataset replay with an operator-chosen cadence and test clock.
use std::{
    net::Ipv4Addr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
};

use chrono::DateTime;
use cynosure_app::{
    MockUser, NoModel, Result, UserHost, UserStorage, api::MessageDraft, morning_digest, router,
    scheduler, web_ask,
};
use cynosure_contract::{
    channel::RunId,
    clock::Clock,
    flow::{Flow, Node, Trigger},
    plugin::NodeKey,
    types::Value,
};
use cynosure_flow_executor::{Start, Status};

struct ReplayClock(AtomicI64);
impl Clock for ReplayClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

fn manual(node: NodeKey) -> Flow {
    Flow {
        title: None,
        trigger: Trigger::Manual,
        entry: "entry".into(),
        nodes: [(
            "entry".into(),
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
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [
        opt_in,
        db,
        zone,
        cadence,
        configure_at,
        replay_at,
        port,
        rest @ ..,
    ] = args.as_slice()
    else {
        return Err(
            "expected --offline DB ZONE CRON CONFIGURE_AT REPLAY_AT PORT [DRAFT_JSON]".into(),
        );
    };
    if opt_in != "--offline" || rest.len() > 1 {
        return Err("explicit --offline required".into());
    }
    let configure_at = DateTime::parse_from_rfc3339(configure_at)?.timestamp_millis();
    let replay_at = DateTime::parse_from_rfc3339(replay_at)?.timestamp_millis();
    if configure_at >= replay_at {
        return Err("replay must follow scheduler configuration".into());
    }
    let clock = Arc::new(ReplayClock(AtomicI64::new(configure_at)));
    let storage = UserStorage::new(db, clock.clone())?.with_scheduler(scheduler::Config::new(
        zone,
        [(morning_digest::EVENT.into(), Some(morning_digest::flow()))].into(),
    )?);
    let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(()))?;
    let listener =
        tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port.parse::<u16>()?)).await?;
    let list = RunId(format!("digest-example:list: {}", uuid::Uuid::new_v4()));
    host.start(
        list.clone(),
        manual(NodeKey {
            plugin: scheduler::PLUGIN.into(),
            name: "list".into(),
        }),
        Start::Manual(Default::default()),
    )
    .await?;
    let task = tokio::spawn({
        let host = host.clone();
        async move { host.drive().await }
    });
    let outputs = completed(&host, &list).await?;
    let Some(Value::List(schedules)) = outputs.get("schedules") else {
        return Err("scheduler list did not return schedules".into());
    };
    let event = Value::Text(morning_digest::EVENT.into());
    if !schedules.iter().any(
        |item| matches!(item, Value::Record(schedule) if schedule.get("event") == Some(&event)),
    ) {
        let run = RunId(format!("digest-example:create: {}", uuid::Uuid::new_v4()));
        host.start(
            run.clone(),
            manual(NodeKey {
                plugin: scheduler::PLUGIN.into(),
                name: "create".into(),
            }),
            Start::Manual(
                [
                    ("event".into(), event),
                    ("expression".into(), Value::Text(cadence.clone())),
                ]
                .into(),
            ),
        )
        .await?;
        completed(&host, &run).await?;
    }
    if let Some(draft) = rest.first() {
        let draft: MessageDraft = serde_json::from_slice(&std::fs::read(draft)?)?;
        // Explicit review-only input assembled by the demo operator. No send
        // adapter is installed, regardless of the recorded decision.
        let run = RunId("digest-example:review".into());
        if let Err(err) = host.status(&run).await {
            if !matches!(
                err.downcast_ref::<cynosure_flow_executor::Error>(),
                Some(cynosure_flow_executor::Error::MissingRun)
            ) {
                return Err(err);
            }
            host.start(
                run.clone(),
                manual(web_ask::registration().key),
                Start::Manual([("draft".into(), web_ask::draft_value(draft))].into()),
            )
            .await?;
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if matches!(
                    host.status(&run).await?,
                    Status::AwaitingReply { .. } | Status::Completed { .. }
                ) {
                    return Ok::<_, Box<dyn std::error::Error + Send + Sync>>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await??;
    }
    clock.0.store(replay_at, Ordering::Relaxed);
    println!("http://{}", listener.local_addr()?);
    axum::serve(
        listener,
        router(
            MockUser::new("local".into(), host).with_time_zone(zone.clone())?,
            PathBuf::from("web/dist"),
        ),
    )
    .await?;
    task.abort();
    Ok(())
}

async fn completed(host: &UserHost, run: &RunId) -> Result<cynosure_contract::types::Bindings> {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Status::Completed { outputs } = host.status(run).await? {
                return Ok::<_, Box<dyn std::error::Error + Send + Sync>>(outputs);
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?
}
