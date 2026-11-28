//! Private Telegram reviewer provisioning and the lifetime of each demo copy.
mod bot;
mod snapshot;
mod usage;

use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

use cynosure_contract::{clock::Clock, think::Effort};
use cynosure_llm_client::{MemoryThink, OpenAiThink};
use ring::hmac;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use time::{OffsetDateTime, format_description::well_known::Rfc3339, macros::datetime};
use tokio::{sync::watch, task::JoinHandle};
use uuid::Uuid;

use crate::{
    DemoClock, MockUser, Result, UserHost, UserStorage, demo_clock, demo_starters,
    meeting_protocol, telegram,
};

pub use snapshot::prepare_snapshot;

const ZONE: &str = "Europe/Moscow";
const MAX_STEPS: u32 = 4;
const INVITE_ATTEMPTS: u32 = 5;
const INVITE_WINDOW: i64 = 600;
const LEGACY_DEMO_START_MS: i64 = datetime!(2026-12-10 08:05 +03:00).unix_timestamp() * 1000;

// Telegram IDs are positive; reserve zero for the shared team workspace.
const TEAM: i64 = 0;

struct Generation {
    name: String,
    opened: i64,
}

pub struct Jury {
    state: Arc<State>,
    bot: bot::Bot,
    usage: usage::Usage,
}

pub(crate) struct State {
    database: PathBuf,
    generations: PathBuf,
    snapshot: PathBuf,
    git: PathBuf,
    model: OpenAiThink,
    invitations: Vec<Invitation>,
    meeting_queue: Option<PathBuf>,
    meeting: meeting_protocol::MeetingPackage,
    active: Mutex<HashMap<i64, Workspace>>,
    mapped: OnceLock<HashSet<i64>>,
    team: OnceLock<Team>,
    wall_clock: Arc<dyn Clock>,
    _lock: File,
}

struct Invitation {
    label: String,
    expires: i64,
    key: hmac::Key,
    expected: hmac::Tag,
}

impl Invitation {
    fn new(label: &str, code: &str, expires: i64) -> Result<Self> {
        if !(1..=32).contains(&label.len())
            || !label
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
        {
            return Err("invalid jury invitation label".into());
        }
        if !(8..=64).contains(&code.len())
            || !code
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        {
            return Err(
                "invalid jury invitation code: expected 8–64 Telegram start characters".into(),
            );
        }
        let key = hmac::Key::new(hmac::HMAC_SHA256, code.as_bytes());
        let expected = hmac::sign(&key, code.as_bytes());
        Ok(Self {
            label: label.into(),
            expires,
            key,
            expected,
        })
    }

    fn accepts(&self, candidate: &str, now: i64) -> bool {
        now < self.expires
            && candidate.len() <= 64
            && hmac::verify(&self.key, candidate.as_bytes(), self.expected.as_ref()).is_ok()
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InvitationConfig {
    label: String,
    code: String,
}

fn invitations(json: &str, expires: OffsetDateTime) -> Result<Vec<Invitation>> {
    let cutoff = OffsetDateTime::parse("2026-12-16T00:00:00+03:00", &Rfc3339)?;
    if expires > cutoff {
        return Err("jury invitations must expire by the end of 15 December (Moscow)".into());
    }
    let configs: Vec<InvitationConfig> =
        serde_json::from_str(json).map_err(|_| "invalid jury invitation list")?;
    let mut labels = HashSet::new();
    let mut codes = HashSet::new();
    configs
        .iter()
        .map(|config| {
            if !labels.insert(&config.label) || !codes.insert(&config.code) {
                return Err("duplicate jury invitation label or code".into());
            }
            Invitation::new(&config.label, &config.code, expires.unix_timestamp())
        })
        .collect()
}

struct Team {
    user: String,
    zone: String,
    chat_replies: bool,
}

struct Workspace {
    user: MockUser,
    host: Arc<UserHost>,
    workers: Vec<JoinHandle<()>>,
    live: watch::Sender<()>,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        for worker in &self.workers {
            worker.abort();
        }
    }
}

enum Admission {
    Accepted,
    Rejected,
    Limited,
}

impl Jury {
    pub fn from_env() -> Result<Option<Self>> {
        let Some(root) = std::env::var_os("CYNOSURE_JURY_STATE") else {
            return Ok(None);
        };
        if !cfg!(unix) {
            return Err("jury demo requires Unix for its private workflow store".into());
        }
        let root = PathBuf::from(root);
        let required = |name| telegram::env_text(name)?.ok_or(name);
        let path = |name| -> Result<PathBuf> {
            let path = PathBuf::from(required(name)?);
            if !path.is_absolute() {
                return Err(name.into());
            }
            Ok(path)
        };
        let snapshot = path("CYNOSURE_JURY_SNAPSHOT")?;
        snapshot::validate(&snapshot)?;
        let git = path("CYNOSURE_JURY_GIT")?;
        let mut meeting =
            meeting_protocol::MeetingPackage::read(&path("CYNOSURE_JURY_MEETING_PACKAGE")?)?;
        if !meeting.is_complete() {
            return Err("jury requires a complete meeting package".into());
        }
        meeting.in_zone(chrono_tz::Europe::Moscow);
        let expires = OffsetDateTime::parse(&required("CYNOSURE_JURY_EXPIRES")?, &Rfc3339)?;
        let invitations = invitations(
            &std::fs::read_to_string(path("CYNOSURE_JURY_CODES_FILE")?)?,
            expires,
        )?;
        let key = required("CYNOSURE_LLM_API_KEY")?;
        let model = OpenAiThink::new(
            "https://openrouter.ai/api/v1",
            &required("CYNOSURE_LLM_MODEL")?,
            Some(&key),
        )?
        .with_reasoning_effort(Effort::Medium);
        let token =
            telegram::configured_token()?.ok_or("jury demo requires a Telegram token source")?;
        let bot = bot::Bot::production(&token, &required("CYNOSURE_PUBLIC_ORIGIN")?)?;
        let mut state = State::open(root, snapshot, git, model, invitations, meeting)?;
        state.meeting_queue = std::env::var_os("CYNOSURE_MEETING_WORKER_QUEUE").map(PathBuf::from);
        let usage = usage::Usage::new(
            state.database.clone(),
            &key,
            &required("CYNOSURE_USAGE_THRESHOLDS")?,
        )?;
        Ok(Some(Self {
            state: Arc::new(state),
            bot,
            usage,
        }))
    }

    pub(crate) fn state(&self) -> Arc<State> {
        self.state.clone()
    }

    pub fn open_team(
        &self,
        storage: UserStorage,
        user: String,
        zone: String,
        chat_replies: bool,
    ) -> Result<Arc<UserHost>> {
        self.state.start_team(
            storage,
            Team {
                user,
                zone,
                chat_replies,
            },
        )
    }

    pub async fn run(self) {
        tokio::join!(
            self.bot.run(&self.state, &self.usage),
            self.usage.run(&self.state.model, &self.bot),
        );
    }
}

impl State {
    fn open(
        root: PathBuf,
        snapshot: PathBuf,
        git: PathBuf,
        model: OpenAiThink,
        invitations: Vec<Invitation>,
        meeting: meeting_protocol::MeetingPackage,
    ) -> Result<Self> {
        if !root.is_absolute() || !git.is_file() {
            return Err("jury requires an absolute state directory and a Git executable".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&root)?;
            let meta = std::fs::symlink_metadata(&root)?;
            if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
                return Err("jury state directory must be private (0700)".into());
            }
        }
        let root = root.canonicalize()?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join("lock"))?;
        lock.try_lock()?;
        let database = root.join("registry.sqlite");
        let generations = root.join("copies");
        std::fs::create_dir_all(&generations)?;
        let conn = connect(&database)?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS reviewer (
                telegram INTEGER PRIMARY KEY,
                generation TEXT NOT NULL,
                opened INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE IF NOT EXISTS reviewer_invitation (
                telegram INTEGER PRIMARY KEY REFERENCES reviewer(telegram),
                label TEXT NOT NULL
            ) STRICT;
            CREATE TABLE IF NOT EXISTS invite_attempt (
                telegram INTEGER NOT NULL,
                at INTEGER NOT NULL
            ) STRICT;
            CREATE INDEX IF NOT EXISTS invite_by_user ON invite_attempt(telegram, at);
            CREATE TABLE IF NOT EXISTS telegram_cursor (
                singleton INTEGER PRIMARY KEY CHECK (singleton=1),
                offset INTEGER NOT NULL
            ) STRICT;
            INSERT OR IGNORE INTO telegram_cursor VALUES (1,0);
        ",
        )?;
        usage::initialize(&conn)?;
        // Interrupted provisioning and previous reset generations are unreachable.
        for entry in std::fs::read_dir(&generations)? {
            let entry = entry?;
            if entry.file_type()?.is_dir()
                && let Some(name) = entry
                    .file_name()
                    .to_str()
                    .filter(|name| Uuid::parse_str(name).is_ok())
                && !conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM reviewer WHERE generation=?1)",
                    [name],
                    |row| row.get::<_, bool>(0),
                )?
            {
                std::fs::remove_dir_all(entry.path())?;
            }
        }
        Ok(Self {
            database,
            generations,
            snapshot,
            git,
            model,
            invitations,
            meeting_queue: None,
            meeting,
            active: Mutex::default(),
            mapped: OnceLock::new(),
            team: OnceLock::new(),
            wall_clock: Arc::new(DemoClock::System),
            _lock: lock,
        })
    }

    fn admit(&self, id: i64, code: &str, now: i64) -> Result<Admission> {
        let mut active = self.active.lock().expect("jury reviewer lock");
        let mut conn = connect(&self.database)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM invite_attempt WHERE at <= ?1",
            [now - INVITE_WINDOW],
        )?;
        let count: u32 = tx.query_row(
            "SELECT count(*) FROM invite_attempt WHERE telegram=?1",
            [id],
            |row| row.get(0),
        )?;
        if count >= INVITE_ATTEMPTS {
            return Ok(Admission::Limited);
        }
        let Some(invitation) = self
            .invitations
            .iter()
            .find(|invite| invite.accepts(code, now))
        else {
            tx.execute(
                "INSERT INTO invite_attempt VALUES (?1,?2)",
                params![id, now],
            )?;
            tx.commit()?;
            return Ok(Admission::Rejected);
        };
        if generation(&tx, id)?.is_none() {
            let (generation, reviewer, start) = self.copy(id)?;
            tx.execute(
                "INSERT INTO reviewer VALUES (?1,?2,?3)",
                params![id, generation.name, generation.opened],
            )?;
            tx.execute(
                "INSERT INTO reviewer_invitation (telegram,label) VALUES (?1,?2)",
                params![id, invitation.label],
            )?;
            tx.commit()?;
            active.insert(id, reviewer);
            let _ = start.send(true);
        }
        Ok(Admission::Accepted)
    }

    fn reset(&self, id: i64) -> Result<bool> {
        let id = self.workspace_id(id);
        let mut active = self.active.lock().expect("jury reviewer lock");
        let conn = connect(&self.database)?;
        if !active.contains_key(&id) && generation(&conn, id)?.is_none() {
            return Ok(false);
        }
        let (generation, reviewer, start) = self.copy(id)?;
        conn.execute(
            "INSERT INTO reviewer VALUES (?1,?2,?3)
             ON CONFLICT(telegram) DO UPDATE SET generation=excluded.generation, opened=excluded.opened",
            params![id, generation.name, generation.opened],
        )?;
        active.insert(id, reviewer);
        let _ = start.send(true);
        Ok(true)
    }

    fn copy(&self, id: i64) -> Result<(Generation, Workspace, watch::Sender<bool>)> {
        let generation = Generation {
            name: Uuid::new_v4().to_string(),
            opened: self.wall_clock.now_ms().div_euclid(1000),
        };
        let directory = tempfile::Builder::new()
            .prefix(&generation.name)
            .rand_bytes(0)
            .tempdir_in(&self.generations)?;
        let temp_db = directory.path().join("demo.sqlite");
        std::fs::copy(&self.snapshot, &temp_db)?;
        #[cfg(unix)]
        crate::workflow_repo::copy_if_present(&self.snapshot, &temp_db)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp_db, std::fs::Permissions::from_mode(0o600))?;
        }
        connect(&temp_db)?.execute(
            "UPDATE mail_decision_scope SET scope=lower(hex(randomblob(16))) WHERE singleton=1",
            [],
        )?;
        let clock = demo_clock::for_copy(
            &temp_db,
            self.wall_clock.clone(),
            self.wall_clock.now_ms(),
            demo_clock::START_MS,
            true,
        )?;
        let (reviewer, start) = self.open_copy(id, &generation, clock)?;
        let _ = directory.keep();
        Ok((generation, reviewer, start))
    }

    fn team_model(&self) -> OpenAiThink {
        self.model
            .clone()
            .with_observer(usage::observer(self.database.clone(), "Команда".into()))
    }

    fn open_team(&self, storage: UserStorage) -> Result<Arc<UserHost>> {
        let storage = storage.with_regular_day_clock(self.wall_clock.clone())?;
        self.open_demo(storage, self.team_model())
    }

    fn open_demo(&self, storage: UserStorage, model: OpenAiThink) -> Result<Arc<UserHost>> {
        let storage = demo_starters::configure_jury(storage, &self.git)?;
        let model = Arc::new(model);
        UserHost::open_jury_demo(
            &storage,
            model.clone(),
            |reader| {
                let think = Arc::new(MemoryThink::open(model.clone(), reader, MAX_STEPS)?);
                Ok(meeting_protocol::ground_jury_meeting_steps(think, model))
            },
            MAX_STEPS,
        )
    }

    pub(crate) fn set_mapped(&self, ids: impl Iterator<Item = u64>) -> Result<()> {
        self.mapped
            .set(ids.map(|id| id as i64).collect())
            .map_err(|_| "jury mapping already configured".into())
    }

    fn workspace_id(&self, id: i64) -> i64 {
        if self.mapped.get().is_some_and(|ids| ids.contains(&id)) {
            TEAM
        } else {
            id
        }
    }

    fn start_team(&self, storage: UserStorage, team: Team) -> Result<Arc<UserHost>> {
        self.team.set(team).map_err(|_| "team already configured")?;
        if let Some(host) = self.resolve(TEAM, |workspace| workspace.host.clone())? {
            return Ok(host);
        }
        let team = self.team.get().expect("configured team");
        let host = self.open_team(storage)?;
        let (workspace, start) = Self::workspace(
            &team.user,
            &team.zone,
            host.clone(),
            None,
            team.chat_replies,
        )?;
        self.active
            .lock()
            .expect("jury workspace lock")
            .insert(TEAM, workspace);
        let _ = start.send(true);
        Ok(host)
    }

    fn open_copy(
        &self,
        id: i64,
        generation: &Generation,
        clock: Arc<dyn Clock>,
    ) -> Result<(Workspace, watch::Sender<bool>)> {
        let storage = UserStorage::new(self.copy_database(generation), clock)?;
        if id == TEAM {
            let team = self.team.get().ok_or("team is not configured")?;
            let storage = storage
                .with_chat_time_zone(team.zone.parse()?)
                .with_meeting_worker_from_env()?;
            let host = self.open_demo(storage, self.team_model())?;
            return Self::workspace(
                &team.user,
                &team.zone,
                host,
                Some(&generation.name),
                team.chat_replies,
            );
        }
        let model = self
            .model
            .clone()
            .with_observer(usage::observer(self.database.clone(), id.to_string()));
        let storage = storage.with_chat_time_zone(ZONE.parse()?);
        let storage = match &self.meeting_queue {
            Some(queue) => {
                storage.with_remote_meeting_copy(queue, ZONE.parse()?, &generation.name)?
            }
            None => storage,
        };
        let host = self.open_demo(storage, model)?;
        // The replay's workflow actor is local to this DB. Browser state
        // and sessions are scoped independently to the exact workspace copy.
        Self::workspace(
            demo_starters::ACTOR,
            ZONE,
            host,
            Some(&generation.name),
            true,
        )
    }

    fn workspace(
        id: &str,
        zone: &str,
        host: Arc<UserHost>,
        generation: Option<&str>,
        chat_replies: bool,
    ) -> Result<(Workspace, watch::Sender<bool>)> {
        let mut user = MockUser::new(id.into(), host.clone()).with_time_zone(zone.into())?;
        if let Some(generation) = generation {
            user = user.with_outbox_scope(generation);
        }
        let (start, mut ready) = watch::channel(false);
        let mut chat_ready = ready.clone();
        let (live, _) = watch::channel(());
        let mut workers = vec![tokio::spawn({
            let host = host.clone();
            async move {
                if ready.wait_for(|open| *open).await.is_ok() {
                    host.drive().await;
                }
            }
        })];
        if chat_replies {
            workers.push(tokio::spawn({
                let host = host.clone();
                async move {
                    if chat_ready.wait_for(|open| *open).await.is_ok() {
                        host.drive_chat_replies().await;
                    }
                }
            }));
        }
        Ok((
            Workspace {
                user,
                host,
                workers,
                live,
            },
            start,
        ))
    }

    fn copy_database(&self, generation: &Generation) -> PathBuf {
        self.generations.join(&generation.name).join("demo.sqlite")
    }

    fn resolve<T>(&self, id: i64, read: impl FnOnce(&Workspace) -> T) -> Result<Option<T>> {
        let mut active = self.active.lock().expect("jury reviewer lock");
        if let Some(reviewer) = active.get(&id) {
            return Ok(Some(read(reviewer)));
        }
        let conn = connect(&self.database)?;
        let Some(generation) = generation(&conn, id)? else {
            return Ok(None);
        };
        let clock = demo_clock::for_copy(
            &self.copy_database(&generation),
            self.wall_clock.clone(),
            generation.opened * 1000,
            LEGACY_DEMO_START_MS,
            false,
        )?;
        let (reviewer, start) = self.open_copy(id, &generation, clock)?;
        let value = read(&reviewer);
        active.insert(id, reviewer);
        let _ = start.send(true);
        Ok(Some(value))
    }

    pub(crate) fn user(&self, id: u64) -> Result<Option<(MockUser, watch::Receiver<()>)>> {
        let Ok(id @ 1..) = i64::try_from(id) else {
            return Ok(None);
        };
        self.workspace_user(self.workspace_id(id))
    }

    pub(crate) fn team_user(&self) -> Result<Option<(MockUser, watch::Receiver<()>)>> {
        self.workspace_user(TEAM)
    }

    fn workspace_user(&self, id: i64) -> Result<Option<(MockUser, watch::Receiver<()>)>> {
        self.resolve(id, |workspace| {
            (workspace.user.clone(), workspace.live.subscribe())
        })
    }

    fn offset(&self) -> Result<i64> {
        Ok(connect(&self.database)?
            .query_row("SELECT offset FROM telegram_cursor", [], |row| row.get(0))?)
    }

    fn advance(&self, offset: i64) -> Result<()> {
        connect(&self.database)?.execute("UPDATE telegram_cursor SET offset=?1", [offset])?;
        Ok(())
    }
}

fn generation(conn: &rusqlite::Connection, id: i64) -> Result<Option<Generation>> {
    let value = conn
        .query_row(
            "SELECT generation, opened FROM reviewer WHERE telegram=?1",
            [id],
            |row| {
                Ok(Generation {
                    name: row.get(0)?,
                    opened: row.get(1)?,
                })
            },
        )
        .optional()?;
    if value
        .as_ref()
        .is_some_and(|generation| Uuid::parse_str(&generation.name).is_err())
    {
        return Err("invalid stored reviewer generation".into());
    }
    Ok(value)
}

fn connect(path: &std::path::Path) -> rusqlite::Result<rusqlite::Connection> {
    let conn = rusqlite::Connection::open(path)?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}
