//! Loopback-only opted-in assignment follow-up composition.
use std::{
    io::BufRead,
    net::Ipv4Addr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

use cynosure_app::{
    DemoClock, MockUser, NoModel, Result, UserStorage,
    assignment_followup::{self, Scope},
    router,
};
use cynosure_contract::{
    ContractFuture,
    clock::Clock,
    think::{Think, ThinkRequest},
    types::Value,
};
use cynosure_flow_executor::Status;
use cynosure_llm_client::{ChatGptThink, MemoryThink};

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct Timed {
    draft: Arc<ChatGptThink>,
    chat: MemoryThink,
}
impl Think for Timed {
    fn think(&self, req: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            let start = Instant::now();
            let is_chat = req.invocation.run.0.starts_with("chat-reply/");
            let result = if is_chat {
                self.chat.think(req).await
            } else {
                self.draft.think(req).await
            };
            println!(
                "provider=chatgpt model=gpt-6.2-sol effort=medium chat={is_chat} elapsed_ms={} provider_outcome={}",
                start.elapsed().as_millis(),
                if result.is_ok() { "ok" } else { "error" }
            );
            result
        })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [mode, db, scope, zone, port, cron, initial, moved, rest @ ..] = args.as_slice() else {
        return Err("usage: assignment_followup --offline|--live-chatgpt DB SCOPE_JSON ZONE PORT CRON INITIAL_TIME MOVED_TIME [DIGEST_CRON]".into());
    };
    let digest = match rest {
        [] => None,
        [cron] => Some(cron),
        _ => return Err("expected at most one digest cron".into()),
    };
    let scope: Scope = serde_json::from_slice(&std::fs::read(scope)?)?;
    let initial = DemoClock::fixed_rfc3339(initial)?.now_ms();
    let moved = DemoClock::fixed_rfc3339(moved)?.now_ms();
    if moved <= initial {
        return Err("clock must move forward".into());
    }
    let clock = Arc::new(TestClock(AtomicI64::new(initial)));
    let storage = UserStorage::new(db, clock.clone())?;
    let judge: Arc<dyn Think> = match mode.as_str() {
        "--offline" => Arc::new(NoModel),
        "--live-chatgpt" => {
            for (key, value) in [
                ("CYNOSURE_LLM_MODEL", "gpt-6.2-sol"),
                ("CYNOSURE_LLM_REASONING_EFFORT", "medium"),
            ] {
                if std::env::var(key).as_deref() != Ok(value) {
                    return Err(format!("live mode requires {key}={value}").into());
                }
            }
            let draft = Arc::new(ChatGptThink::from_env()?);
            let chat = MemoryThink::open(draft.clone(), storage.open_memory()?.reader(), 4)?;
            Arc::new(Timed { draft, chat })
        }
        _ => return Err("expected explicit --offline or --live-chatgpt".into()),
    };
    let host =
        assignment_followup::open_with_digest(storage, zone, scope, judge, digest.is_some())?;
    let listener =
        tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port.parse::<u16>()?)).await?;
    let app = router(
        MockUser::new("local".into(), host.clone()).with_time_zone(zone.clone())?,
        PathBuf::from("web/dist"),
    );
    let schedule = assignment_followup::create_schedule(&host, cron.clone()).await?;
    let digest_schedule = match digest {
        Some(cron) => Some(assignment_followup::create_digest_schedule(&host, cron.clone()).await?),
        None => None,
    };
    tokio::spawn({
        let host = host.clone();
        async move { host.drive().await }
    });
    if mode == "--live-chatgpt" {
        let host = host.clone();
        tokio::spawn(async move { host.drive_chat_replies().await });
    }
    for schedule in [Some(schedule), digest_schedule].into_iter().flatten() {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match host.status(&schedule).await? {
                    Status::Completed { .. } => return Ok(()),
                    Status::Failed { .. } => {
                        return Err::<(), Box<dyn std::error::Error + Send + Sync>>(
                            "scheduler rejected the schedule".into(),
                        );
                    }
                    _ => tokio::time::sleep(Duration::from_millis(25)).await,
                }
            }
        })
        .await
        .map_err(|_| "schedule creation did not complete")?
        .map_err(|_| "scheduler rejected the schedule")?;
    }
    clock.0.store(moved, Ordering::SeqCst);
    if digest.is_some() {
        std::thread::spawn(move || {
            for line in std::io::stdin()
                .lock()
                .lines()
                .map_while(std::result::Result::ok)
            {
                match DemoClock::fixed_rfc3339(line.trim()) {
                    Ok(next) if next.now_ms() > clock.now_ms() => {
                        clock.0.store(next.now_ms(), Ordering::SeqCst)
                    }
                    _ => eprintln!("clock change must be a later RFC3339 timestamp"),
                }
            }
        });
    }
    println!("http://{}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}
