//! Explicit, one-shot loopback composition. No producer drives before POST.
use std::{
    collections::HashSet,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use chrono::{DateTime, Duration as ChronoDuration};
use cynosure_contract::{chat::ChatBody, clock::Clock, think::Think};
use cynosure_flow_executor::Status;
use cynosure_llm_client::{ChatGptThink, MemoryThink};
use cynosure_memory_store::MemoryReader;

use crate::{
    MockUser, Result, UserHost, UserStorage, assignment_followup, demo_import, morning_digest,
    scheduler, triage,
};

const ZONE: &str = "Europe/Moscow";
const MORNING: &str = "2026-12-10T08:00:00+03:00";
const CADENCE: &str = "0 8 10 12 *";
const DATE: &str = "2026-12-10";
const MODEL: &str = "gpt-6.2-sol";

struct ClockAtMorning {
    at: i64,
    started: Mutex<Option<Instant>>,
}

impl Clock for ClockAtMorning {
    fn now_ms(&self) -> i64 {
        self.started
            .lock()
            .expect("demo clock lock")
            .map_or(self.at - 60_000, |start| {
                // Keep the replay on December 10 even if this listener is left open.
                self.at
                    + (start.elapsed().as_millis() as i64)
                        .min(ChronoDuration::hours(16).num_milliseconds() - 1)
            })
    }
}

#[derive(Clone, Copy, PartialEq, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Idle,
    Running,
    Done,
    Failed,
}

pub(crate) struct Demo {
    clock: Arc<ClockAtMorning>,
    host: Arc<UserHost>,
    phase: Mutex<Phase>,
    import_pending: bool,
}

impl Demo {
    async fn prepare(
        archive: &Path,
        db: &Path,
        model: Arc<dyn Think>,
        research: Option<Arc<dyn cynosure_llm_client::ModelStep>>,
        triage_model: impl FnOnce(MemoryReader) -> Result<Arc<dyn Think>>,
    ) -> Result<Arc<Self>> {
        let clock = morning_clock()?;
        demo_import::import_with_storage(archive, UserStorage::new(db, clock.clone())?).await?;
        let storage = morning_storage(db, &clock, model, research)?;
        let host = UserHost::open_triage(&storage, triage_model)?;
        Ok(Arc::new(Self {
            clock,
            host,
            phase: Mutex::new(Phase::Idle),
            import_pending: true,
        }))
    }

    pub(crate) fn phase(&self) -> Phase {
        *self.phase.lock().expect("demo phase lock")
    }

    pub(crate) fn start(self: &Arc<Self>) -> Phase {
        let mut phase = self.phase.lock().expect("demo phase lock");
        if *phase == Phase::Idle {
            *phase = Phase::Running;
            let demo = self.clone();
            tokio::spawn(async move {
                let finished = if demo.morning().await.is_ok() {
                    Phase::Done
                } else {
                    // Neither input nor provider output belongs in the server log.
                    eprintln!("live morning stopped before publishing a summary");
                    Phase::Failed
                };
                *demo.phase.lock().expect("demo phase lock") = finished;
                if finished == Phase::Done {
                    // Resume ordinary projection and decision handling after the
                    // morning has taken ownership of its pending decisions.
                    demo.host.drive().await;
                }
            });
        }
        *phase
    }

    async fn morning(&self) -> Result<()> {
        let host = &self.host;
        // Configure through the scheduler, while the replay clock is still
        // before the occurrence. Do not run general chat reconciliation yet.
        if host.demo_starters.is_none() {
            let schedule =
                assignment_followup::create_digest_schedule(host, CADENCE.into()).await?;
            for _ in 0..8 {
                if matches!(host.status(&schedule).await?, Status::Completed { .. }) {
                    break;
                }
                host.tick_scheduler().await?;
                host.poll_run(&schedule).await?;
            }
            if !matches!(host.status(&schedule).await?, Status::Completed { .. }) {
                return Err("could not configure the morning schedule".into());
            }
        }

        if self.import_pending {
            let _activity = host.activity.mail.begin();
            let mut processed = 0;
            while let Some((run, _)) = host.next_mail().await? {
                if matches!(
                    triage::evaluation::drive_one(host, &run).await?,
                    triage::evaluation::End::Failed
                ) {
                    eprintln!("live morning inbox triage stopped after {processed} messages");
                    return Err("inbox triage did not reach a decision or completion".into());
                }
                processed += 1;
            }
            eprintln!("live morning inbox triage processed {processed} messages");
        }

        let existing: HashSet<_> = host.executor.runs().await?.into_iter().collect();
        let started = Instant::now();
        *self.clock.started.lock().expect("demo clock lock") = Some(started);
        host.tick_scheduler().await?;
        let runs: Vec<_> = host
            .executor
            .runs()
            .await?
            .into_iter()
            .filter(|run| !existing.contains(run))
            .collect();
        let [run] = runs.as_slice() else {
            return Err("expected one morning occurrence".into());
        };
        loop {
            // The ordinary driver owns collection, checks, delay notices,
            // backoff and widget delivery. Poll our chat projection, not the model.
            host.drive_once().await;
            if host
                .chat
                .history(None, 1)?
                .messages
                .iter()
                .any(|msg| matches!(&msg.body, ChatBody::Morning { date, .. } if date == DATE))
            {
                let usage = host.compose.usage(run)?;
                eprintln!(
                    "live morning {}: elapsed_ms={} {usage}; calls_without_usage={}",
                    run.0,
                    started.elapsed().as_millis(),
                    usage.calls - usage.metered_calls
                );
                return Ok(());
            }
            if matches!(
                host.status(run).await?,
                Status::Failed { .. } | Status::Denied | Status::Completed { .. }
            ) {
                return Err("morning run ended without publishing".into());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn router(self: &Arc<Self>, assets: PathBuf) -> Result<axum::Router> {
        let actor = if self.host.demo_starters.is_some() {
            crate::demo_starters::ACTOR.into()
        } else {
            uuid::Uuid::new_v4().to_string()
        };
        let user = MockUser::new(actor, self.host.clone()).with_time_zone(ZONE.into())?;
        Ok(crate::web::with_live_morning(user, assets, self.clone()))
    }
}

pub async fn run(archive: &Path, port: u16) -> Result<()> {
    let assets = PathBuf::from("web/dist");
    if !assets.join("index.html").is_file() {
        return Err("frontend is not built; run just build-web".into());
    }
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    std::fs::create_dir_all("tmp")?;
    let private = builder.prefix("cynosure-live-morning-").tempdir_in("tmp")?;
    // Constructing the client does not read credentials or contact the provider.
    let client = Arc::new(ChatGptThink::new(MODEL)?);
    let demo = Demo::prepare(
        archive,
        &private.path().join("demo.sqlite"),
        client.clone(),
        Some(client.clone()),
        |reader| Ok(Arc::new(MemoryThink::open(client, reader, 4)?)),
    )
    .await?;
    serve(demo, assets, port).await
}

async fn serve(demo: Arc<Demo>, assets: PathBuf, port: u16) -> Result<()> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    eprintln!(
        "Live morning: http://{} (click ‘демо: утро’ only for data approved for the configured model)",
        listener.local_addr()?
    );
    axum::serve(listener, demo.router(assets)?).await?;
    Ok(())
}

fn morning_clock() -> Result<Arc<ClockAtMorning>> {
    Ok(Arc::new(ClockAtMorning {
        at: DateTime::parse_from_rfc3339(MORNING)?.timestamp_millis(),
        started: Mutex::new(None),
    }))
}

fn morning_storage(
    db: &Path,
    clock: &Arc<ClockAtMorning>,
    model: Arc<dyn Think>,
    research: Option<Arc<dyn cynosure_llm_client::ModelStep>>,
) -> Result<UserStorage> {
    let storage = UserStorage::new(db, clock.clone())?.with_morning_model(model);
    let storage = match research {
        Some(research) => storage.with_morning_research(research),
        None => storage,
    };
    Ok(storage.with_scheduler(scheduler::Config::new(
        ZONE,
        [(morning_digest::EVENT.into(), Some(morning_digest::flow()))].into(),
    )?))
}

struct SettledMail;
impl cynosure_llm_client::ModelStep for SettledMail {
    fn step<'a>(
        &'a self,
        _: &'a cynosure_contract::think::ThinkRequest,
        _: &'a [cynosure_llm_client::ToolTurn],
        _: cynosure_llm_client::ToolMode,
    ) -> cynosure_llm_client::StepFuture<'a> {
        Box::pin(async {
            Err(cynosure_llm_client::ThinkError::Configuration(
                "checkpoint mail research disabled",
            ))
        })
    }
}

fn check_checkpoint(db: &Path) -> Result<()> {
    if !crate::triage::replay::is_replay_db(db)? {
        return Err("expected a replay checkpoint copy".into());
    }
    let check =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let settled: bool = check.query_row(
        "SELECT released > 0 AND released = (SELECT count(*) FROM mail_ingestion_v1)
            AND NOT EXISTS (SELECT 1 FROM mail_ingestion_v1 WHERE status <> 'applied')
            AND NOT EXISTS (SELECT 1 FROM mail_ingestion_recovery_v1 WHERE settled = 0)
            AND NOT EXISTS (SELECT 1 FROM morning_usage)
           FROM demo_mail_replay_v1 WHERE singleton = 1",
        [],
        |row| row.get(0),
    )?;
    if !settled {
        return Err("checkpoint must have settled mail and no previous morning model calls".into());
    }
    Ok(())
}

/// Open only a disposable, operator-verified copy. No archive import or mail
/// research takes place; retain the mail catalog for the live approval runs.
pub async fn run_checkpoint(db: &Path, port: u16) -> Result<()> {
    check_checkpoint(db)?;
    let assets = PathBuf::from("web/dist");
    if !assets.join("index.html").is_file() {
        return Err("frontend is not built; run just build-web".into());
    }
    let clock = morning_clock()?;
    let model = Arc::new(ChatGptThink::new(MODEL)?);
    // The same client researches with memory tools, then compresses.
    let storage = morning_storage(db, &clock, model.clone(), Some(model))?;
    let regular_day = crate::demo_starters::is_regular_day(db)?;
    let storage = if regular_day {
        crate::demo_starters::configure(storage)?
    } else {
        storage
    };
    let host = UserHost::open_ingestion(&storage, Arc::new(SettledMail), 1)?;
    let pages = host.chat.pending_pages()?;
    let authorities = host.list_mail_decisions(64).await?;
    if pages.len() != authorities.len() {
        return Err("checkpoint pending pages and live mail authorities disagree".into());
    }
    eprintln!(
        "Checkpoint ready: pending_pages={} live_mail_authorities={}",
        pages.len(),
        authorities.len()
    );
    serve(
        Arc::new(Demo {
            clock,
            host,
            phase: Mutex::new(Phase::Idle),
            import_pending: false,
        }),
        assets,
        port,
    )
    .await
}

#[cfg(test)]
mod tests;
