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
use cynosure_llm_client::{ChatGptThink, MemoryThink, ModelStep};
use cynosure_memory_store::MemoryReader;

use crate::{
    DemoClock, MockUser, NoModel, Result, UserHost, UserStorage, assignment_followup, demo_clock,
    demo_import, meeting_protocol, morning_digest, scheduler, triage,
};

const ZONE: &str = "Europe/Moscow";
const MORNING: &str = "2026-12-10T08:00:00+03:00";
const CADENCE: &str = "0 8 10 12 *";
const DATE: &str = "2026-12-10";
const MODEL: &str = "gpt-6.2-sol";

struct ClockAtMorning {
    at: i64,
    shoot: bool,
    time: Mutex<DemoTime>,
}

struct DemoTime {
    offset_ms: i64,
    resumed_at: Option<Instant>,
}

impl DemoTime {
    fn offset_ms(&self) -> i64 {
        let elapsed = self
            .resumed_at
            .map_or(0, |at| at.elapsed().as_millis() as i64);
        // Stay on December 10 even if the listener is left open.
        (self.offset_ms + elapsed).min(ChronoDuration::hours(16).num_milliseconds() - 1)
    }
}

impl ClockAtMorning {
    fn pause_at(&self, earliest_offset_ms: i64) {
        let mut time = self.time.lock().expect("demo clock lock");
        time.offset_ms = time.offset_ms().max(earliest_offset_ms);
        time.resumed_at = None;
    }

    fn resume(&self) {
        self.time
            .lock()
            .expect("demo clock lock")
            .resumed_at
            .get_or_insert_with(Instant::now);
    }
}

impl Clock for ClockAtMorning {
    fn now_ms(&self) -> i64 {
        self.at + self.time.lock().expect("demo clock lock").offset_ms()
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
    replay_clock: Option<Arc<ClockAtMorning>>,
    host: Arc<UserHost>,
    phase: Mutex<Phase>,
    import_pending: bool,
    meeting: Option<MeetingTake>,
}

pub struct MeetingTake {
    package: meeting_protocol::MeetingPackage,
    phase: Mutex<Phase>,
}

impl MeetingTake {
    pub fn load(path: &Path) -> Result<Self> {
        Self::new(meeting_protocol::MeetingPackage::read(path)?)
    }

    fn new(mut package: meeting_protocol::MeetingPackage) -> Result<Self> {
        let before = DateTime::parse_from_rfc3339(MORNING)? - ChronoDuration::minutes(1);
        if !package.complete_before(before) {
            return Err("expected a complete meeting package from before the shoot".into());
        }
        package.in_zone(chrono_tz::Europe::Moscow);
        Ok(Self {
            package,
            phase: Mutex::new(Phase::Idle),
        })
    }
}

impl Demo {
    async fn prepare(
        archive: &Path,
        db: &Path,
        model: Arc<dyn Think>,
        research: Option<Arc<dyn ModelStep>>,
        triage_model: impl FnOnce(MemoryReader) -> Result<Arc<dyn Think>>,
    ) -> Result<Arc<Self>> {
        let clock = morning_clock(false)?;
        demo_import::import_with_storage(archive, UserStorage::new(db, clock.clone())?).await?;
        let storage = morning_storage(db, clock.clone(), model, research)?;
        let host = UserHost::open_triage(&storage, triage_model)?;
        Ok(Arc::new(Self {
            replay_clock: Some(clock),
            host,
            phase: Mutex::new(Phase::Idle),
            import_pending: true,
            meeting: None,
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
                if finished == Phase::Done
                    && let Some(clock) = &demo.replay_clock
                {
                    clock.resume();
                }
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

    pub(crate) fn meeting_phase(&self) -> Option<Phase> {
        self.meeting
            .as_ref()
            .map(|take| *take.phase.lock().expect("meeting phase lock"))
    }

    pub(crate) fn start_meeting(self: &Arc<Self>) -> Option<Phase> {
        let take = self.meeting.as_ref()?;
        if self.phase() != Phase::Done {
            return None;
        }
        let mut phase = take.phase.lock().expect("meeting phase lock");
        if *phase == Phase::Idle {
            *phase = Phase::Running;
            let demo = self.clone();
            tokio::spawn(async move {
                let take = demo.meeting.as_ref().expect("configured meeting take");
                let phase = if demo.process_meeting(take).await.is_ok() {
                    Phase::Done
                } else {
                    eprintln!("meeting protocol demo stopped before publishing a draft");
                    Phase::Failed
                };
                demo.replay_clock
                    .as_ref()
                    .expect("meeting replay clock")
                    .resume();
                *take.phase.lock().expect("meeting phase lock") = phase;
            });
        }
        Some(*phase)
    }

    async fn process_meeting(&self, take: &MeetingTake) -> Result<()> {
        // Pause during model work so live and recorded drafts share a time.
        // Between actions, ordinary decision grace periods run on the demo clock.
        self.replay_clock
            .as_ref()
            .expect("meeting replay clock")
            .pause_at(ChronoDuration::minutes(5).num_milliseconds());
        let silent = take.package.transcript()?.segment_count() == 0;
        let run = meeting_protocol::ingest_package(&self.host, take.package.clone()).await?;
        loop {
            match self.host.status(&run).await {
                Ok(Status::AwaitingReply { request })
                    if request.node == crate::web_ask::registration().key =>
                {
                    crate::chat::sync(&self.host).await?;
                    return Ok(());
                }
                Ok(Status::Completed { .. }) if silent => return Ok(()),
                Ok(Status::Failed { .. } | Status::Denied | Status::Completed { .. }) => {
                    return Err("meeting run ended without a draft".into());
                }
                Err(err)
                    if !matches!(
                        err.downcast_ref::<cynosure_flow_executor::Error>(),
                        Some(cynosure_flow_executor::Error::MissingRun)
                    ) =>
                {
                    return Err(err);
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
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
        if let Some(clock) = &self.replay_clock {
            clock.pause_at(0);
            if !clock.shoot {
                clock.resume();
            }
        }
        host.tick_scheduler().await?;
        host.dispatch_authored_schedules().await?;
        let mut runs = Vec::new();
        for run in host.executor.runs().await? {
            if !existing.contains(&run)
                && (host.demo_starters.is_none()
                    || host
                        .authored_run_version(&run)
                        .await?
                        .is_some_and(|version| version.name == morning_digest::EVENT))
            {
                runs.push(run);
            }
        }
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
            if self.replay_clock.as_ref().is_some_and(|clock| clock.shoot)
                && host.compose.waiting(run)
            {
                return Err("morning model failed during the shoot".into());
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
    let assets = web_assets()?;
    let private = private_database_dir()?;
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

fn web_assets() -> Result<PathBuf> {
    let assets = PathBuf::from("web/dist");
    if !assets.join("index.html").is_file() {
        return Err("frontend is not built; run just build-web".into());
    }
    Ok(assets)
}

fn private_database_dir() -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    std::fs::create_dir_all("tmp")?;
    Ok(builder.prefix("cynosure-demo-").tempdir_in("tmp")?)
}

pub async fn run_shoot(
    archive: &Path,
    recording: &Path,
    port: u16,
    meeting: MeetingTake,
) -> Result<()> {
    let assets = web_assets()?;
    let private = private_database_dir()?;
    let db = private.path().join("demo.sqlite");
    let model = Arc::new(ChatGptThink::replay(MODEL, recording)?);
    triage::replay::run_regular_day(
        archive,
        &db,
        model.clone(),
        triage::replay::REGULAR_DAY_MAX_STEPS,
    )
    .await?;
    let demo = checkpoint(&db, model.clone(), Some(model), Some(meeting)).await?;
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

fn morning_clock(shoot: bool) -> Result<Arc<ClockAtMorning>> {
    Ok(Arc::new(ClockAtMorning {
        at: DateTime::parse_from_rfc3339(MORNING)?.timestamp_millis(),
        shoot,
        time: Mutex::new(DemoTime {
            offset_ms: -60_000,
            resumed_at: None,
        }),
    }))
}

fn morning_storage(
    db: &Path,
    clock: Arc<dyn Clock>,
    model: Arc<dyn Think>,
    research: Option<Arc<dyn ModelStep>>,
) -> Result<UserStorage> {
    let storage = UserStorage::new(db, clock)?.with_morning_model(model);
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

fn check_checkpoint(db: &Path, published: bool) -> Result<()> {
    if !crate::triage::replay::is_replay_db(db)? {
        return Err("expected a replay checkpoint copy".into());
    }
    let check =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let settled: bool = check.query_row(
        "SELECT released > 0 AND released = (SELECT count(*) FROM mail_ingestion_v1)
            AND NOT EXISTS (SELECT 1 FROM mail_ingestion_v1 WHERE status <> 'applied')
            AND NOT EXISTS (SELECT 1 FROM mail_ingestion_recovery_v1 WHERE settled = 0)
            AND (?1 OR NOT EXISTS (SELECT 1 FROM morning_usage))
           FROM demo_mail_replay_v1 WHERE singleton = 1",
        [published],
        |row| row.get(0),
    )?;
    if !settled {
        return Err(if published {
            "checkpoint must have settled mail"
        } else {
            "checkpoint must have settled mail and no previous morning model calls"
        }
        .into());
    }
    Ok(())
}

/// Open only a disposable, operator-verified copy. No archive import or mail
/// research takes place; retain the mail catalog for the live approval runs.
pub async fn run_checkpoint(db: &Path, port: u16, meeting: Option<MeetingTake>) -> Result<()> {
    let assets = web_assets()?;
    let model = Arc::new(ChatGptThink::new(MODEL)?);
    let demo = checkpoint(db, model.clone(), Some(model), meeting).await?;
    serve(demo, assets, port).await
}

/// Review a published regular-day snapshot using its original effect adapters
/// and a disposable database copy. There is no model or morning trigger.
pub async fn serve_published(db: &Path, port: u16) -> Result<()> {
    serve_published_chat(db, port, None, None).await
}

/// Exercise live chat on an approved, disposable copy of the published day.
pub async fn serve_published_live(db: &Path, git: &Path, port: u16) -> Result<()> {
    serve_published_chat(
        &db.canonicalize()?,
        port,
        Some((git, published_live_model()?)),
        None,
    )
    .await
}

/// Exercise chat-authored capture against real wall time on a disposable regular day.
pub async fn serve_published_meetings(
    db: &Path,
    git: &Path,
    port: u16,
    directory: &Path,
    seccomp: &Path,
) -> Result<()> {
    let model = published_live_model()?;
    let worker = meeting_protocol::WorkerConfig::docker_with_options(
        directory,
        ZONE.parse()?,
        seccomp,
        meeting_protocol::DockerWorkerOptions {
            openrouter_transcription: true,
            keep_audio: true,
        },
    )?;
    serve_published_chat(&db.canonicalize()?, port, Some((git, model)), Some(worker)).await
}

fn published_live_model() -> Result<Arc<ChatGptThink>> {
    if std::env::var_os("CYNOSURE_MODEL_REPLAY").is_some() {
        return Err("unset CYNOSURE_MODEL_REPLAY for live chat".into());
    }
    Ok(Arc::new(ChatGptThink::from_env()?))
}

async fn serve_published_chat(
    db: &Path,
    port: u16,
    live: Option<(&Path, Arc<ChatGptThink>)>,
    meetings: Option<meeting_protocol::WorkerConfig>,
) -> Result<()> {
    check_checkpoint(db, true)?;
    if !crate::demo_starters::is_regular_day(db)? {
        return Err("expected a regular-day replay checkpoint copy".into());
    }
    let assets = web_assets()?;
    let storage = if meetings.is_some() {
        UserStorage::new(db, Arc::new(DemoClock::System))?
            .with_morning_model(Arc::new(NoModel))
            .with_scheduler(scheduler::Config::new(
                ZONE,
                [(morning_digest::EVENT.into(), Some(morning_digest::flow()))].into(),
            )?)
    } else {
        morning_storage(db, regular_day_clock(db)?, Arc::new(NoModel), None)?
    };
    let chat_replies = live.is_some();
    let host = if let Some((git, model)) = live {
        let storage = crate::demo_starters::configure_jury(storage, git)?;
        let build_think = |reader| -> Result<Arc<dyn Think>> {
            Ok(Arc::new(MemoryThink::open(model, reader, 8)?))
        };
        if let Some(worker) = meetings {
            UserHost::open_ingestion_with_meetings(
                &storage,
                Arc::new(SettledMail),
                build_think,
                worker,
            )?
        } else {
            UserHost::open_ingestion_with_think(&storage, Arc::new(SettledMail), 1, build_think)?
        }
    } else {
        let storage = crate::demo_starters::configure(storage)?;
        UserHost::open_ingestion(&storage, Arc::new(SettledMail), 1)?
    };
    let history = host.chat.history(None, 50)?;
    if !history
        .messages
        .iter()
        .any(|message| matches!(&message.body, ChatBody::Morning { date, .. } if date == DATE))
    {
        return Err("checkpoint has no published December 10 morning".into());
    }
    let user = MockUser::new(crate::demo_starters::ACTOR.into(), host.clone())
        .with_time_zone(ZONE.into())?;
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    eprintln!("Published morning: http://{}", listener.local_addr()?);
    let chat_worker = chat_replies.then(|| {
        let host = host.clone();
        tokio::spawn(async move { host.drive_chat_replies().await })
    });
    let worker = tokio::spawn(async move { host.drive().await });
    let result = axum::serve(listener, crate::router(user, assets)).await;
    if let Some(worker) = chat_worker {
        worker.abort();
    }
    worker.abort();
    Ok(result?)
}

fn regular_day_clock(db: &Path) -> Result<Arc<dyn Clock>> {
    demo_clock::regular_day(db, Arc::new(DemoClock::System))
}

async fn checkpoint(
    db: &Path,
    model: Arc<dyn Think>,
    research: Option<Arc<dyn ModelStep>>,
    meeting: Option<MeetingTake>,
) -> Result<Arc<Demo>> {
    check_checkpoint(db, false)?;
    let regular_day = crate::demo_starters::is_regular_day(db)?;
    let replay_clock = if regular_day && meeting.is_none() {
        None
    } else {
        Some(morning_clock(meeting.is_some())?)
    };
    let clock: Arc<dyn Clock> = match &replay_clock {
        Some(clock) => clock.clone(),
        None => regular_day_clock(db)?,
    };
    let storage = morning_storage(db, clock, model.clone(), research)?;
    let storage = if regular_day || meeting.is_some() {
        storage.with_demo_replay()
    } else {
        storage
    };
    let storage = if regular_day {
        crate::demo_starters::configure(storage)?
    } else {
        storage
    };
    let host = if meeting.is_some() {
        UserHost::open_shoot(&storage, Arc::new(SettledMail), model)?
    } else {
        UserHost::open_ingestion(&storage, Arc::new(SettledMail), 1)?
    };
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
    Ok(Arc::new(Demo {
        replay_clock,
        host,
        phase: Mutex::new(Phase::Idle),
        import_pending: false,
        meeting,
    }))
}

#[cfg(test)]
mod tests;
