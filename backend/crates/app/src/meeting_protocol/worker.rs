mod docker;
mod pull;

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use chrono_tz::Tz;
use cynosure_contract::{
    approval::CapabilityApproval,
    channel::{NodeOutcome, RunId},
    flow::{Flow, Node, Trigger},
    plugin::{NodeKey, NodeRegistration},
    types::{Bindings, Type, Value},
};
use cynosure_flow_executor::{Error as FlowError, Start};
use cynosure_plugin_channels::PluginEndpoint;
use rusqlite::{TransactionBehavior::Immediate, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    MeetingPackage,
    model::as_text,
    package::{Meeting, Platform, Status, timestamp},
    packages::Packages,
};
use crate::{Result, UserHost};

#[derive(Clone)]
pub struct WorkerConfig {
    root: PathBuf,
    zone: Tz,
    launcher: Arc<dyn Launcher>,
}

#[derive(Clone, Copy, Default)]
pub struct DockerWorkerOptions {
    pub openrouter_transcription: bool,
    pub keep_audio: bool,
}

impl WorkerConfig {
    /// Use local faster-whisper and discard the audio after successful transcription.
    pub fn docker(root: &Path, zone: Tz, seccomp: &Path) -> Result<Self> {
        Self::docker_with_options(root, zone, seccomp, DockerWorkerOptions::default())
    }

    /// Provision a private directory outside git or under a linked worktree's ignored tmp/.
    /// On Linux the worker runs as UID 1000 and needs write access to results/.
    pub fn docker_with_options(
        root: &Path,
        zone: Tz,
        seccomp: &Path,
        options: DockerWorkerOptions,
    ) -> Result<Self> {
        Self::new(root, zone, Arc::new(docker::Docker::new(seccomp, options)?))
    }

    pub fn remote(root: &Path, zone: Tz, queue: &Path) -> Result<Self> {
        Self::new(root, zone, Arc::new(pull::Queue::open(queue)?))
    }

    pub(crate) fn remote_copy(
        database: &Path,
        zone: Tz,
        queue: &Path,
        copy_id: &str,
    ) -> Result<Self> {
        Self::new(
            &private_root(database)?,
            zone,
            Arc::new(pull::Queue::open(queue)?.for_copy(copy_id)),
        )
    }

    pub(crate) fn from_env(database: &Path) -> Result<Option<Self>> {
        let queue = std::env::var_os("CYNOSURE_MEETING_WORKER_QUEUE");
        let token_file = std::env::var_os("CYNOSURE_MEETING_WORKER_TOKEN_FILE");
        let seccomp = std::env::var_os("CYNOSURE_MEETING_WORKER_SECCOMP");
        if queue.is_none() && token_file.is_none() && seccomp.is_none() {
            return Ok(None);
        }
        let zone = std::env::var("CYNOSURE_USER_TIME_ZONE")
            .unwrap_or_else(|_| "UTC".into())
            .parse()?;
        let root = private_root(database)?;
        match (queue, token_file, seccomp) {
            (Some(queue), Some(_), None) => Self::remote(&root, zone, Path::new(&queue)).map(Some),
            (None, None, Some(seccomp)) => Self::docker_with_options(
                &root,
                zone,
                Path::new(&seccomp),
                DockerWorkerOptions {
                    openrouter_transcription: true,
                    keep_audio: true,
                },
            )
            .map(Some),
            _ => Err(
                "configure a meeting worker queue and token file or a local seccomp profile".into(),
            ),
        }
    }

    fn new(root: &Path, zone: Tz, launcher: Arc<dyn Launcher>) -> Result<Self> {
        let root = root.canonicalize()?;
        let repo = root.ancestors().find(|dir| dir.join(".git").exists());
        if !root.is_dir()
            || repo.is_some_and(|dir| {
                !dir.join(".git").is_file() || !root.starts_with(dir.join("tmp"))
            })
        {
            return Err("meeting worker needs a private directory outside git or under linked worktree tmp/".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if root.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(
                    "meeting worker directory must be accessible only to its owner (0700)".into(),
                );
            }
        }
        Ok(Self {
            root,
            zone,
            launcher,
        })
    }
}

fn private_root(database: &Path) -> Result<PathBuf> {
    let root = database.with_extension("meeting-worker");
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(&root) {
        Ok(()) => (),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(err) => return Err(err.into()),
    }
    Ok(root)
}

pub(crate) fn join_node() -> NodeKey {
    NodeKey {
        plugin: super::TRIGGER.into(),
        name: "join".into(),
    }
}

/// Queue a trusted invitation for the usual in-app approval.
pub async fn request_join(host: &UserHost, invitation: &[u8]) -> Result<RunId> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Invitation {
        platform: String,
        link: String,
        title: String,
        start: String,
        end: String,
    }

    let invitation: Invitation = serde_json::from_slice(invitation)?;
    let inputs = [
        ("platform".into(), Value::Text(invitation.platform)),
        ("link".into(), Value::Text(invitation.link)),
        ("title".into(), Value::Text(invitation.title)),
        ("start".into(), Value::Time(invitation.start)),
        ("end".into(), Value::Time(invitation.end)),
    ]
    .into();
    let mut scheduled = meeting(&inputs)?;
    scheduled.in_zone(chrono_tz::UTC);
    let digest = Sha256::digest(serde_json::to_vec(&scheduled)?);
    let run = RunId(format!("meeting-join/{digest:x}"));
    let flow = Flow {
        title: None,
        trigger: Trigger::Manual,
        entry: "join".into(),
        nodes: [(
            "join".into(),
            Node::Plugin {
                node: join_node(),
                add_approval: false,
                overrides: vec![],
            },
        )]
        .into(),
        control_edges: Default::default(),
        data_edges: vec![],
        titles: Default::default(),
    };
    match host.start(run.clone(), flow, Start::Manual(inputs)).await {
        Ok(_) => Ok(run),
        Err(err) if matches!(err.downcast_ref::<FlowError>(), Some(FlowError::Conflict)) => {
            host.status(&run).await?;
            Ok(run)
        }
        Err(err) => Err(err),
    }
}

pub(super) fn registration() -> NodeRegistration {
    NodeRegistration {
        key: join_node(),
        inputs: [
            ("platform", Type::Text),
            ("link", Type::Text),
            ("title", Type::Text),
            ("start", Type::Time),
            ("end", Type::Time),
        ]
        .into_iter()
        .map(|(name, ty)| (name.into(), ty))
        .collect(),
        outputs: [("meeting_id".into(), Type::Text)].into(),
        approval: CapabilityApproval::Required,
        slot_requirements: vec![],
    }
}

pub(super) fn freeze(node: &NodeKey, inputs: &Bindings) -> Option<Bindings> {
    (*node == join_node() && meeting(inputs).is_ok()).then(|| inputs.clone())
}

fn meeting(inputs: &Bindings) -> Result<Meeting> {
    let string = |name| as_text(inputs.get(name).ok_or("missing meeting join input")?);
    let at = |name| match inputs.get(name) {
        Some(Value::Time(value)) => timestamp(name, value),
        _ => Err("missing scheduled time for meeting join".into()),
    };
    let meeting = Meeting {
        platform: match string("platform")? {
            "mts-link" => Platform::MtsLink,
            "telemost" => Platform::Telemost,
            _ => return Err("meeting platform must be mts-link or telemost".into()),
        },
        link: string("link")?.into(),
        title: string("title")?.trim().into(),
        start: at("start")?,
        end: at("end")?,
    };
    meeting.validate()?;
    let url = meeting.link_url()?;
    let host = url.host_str().unwrap_or_default();
    let matches = match meeting.platform {
        Platform::MtsLink => ["mts-link.ru", "webinar.ru"].iter().any(|domain| {
            host == *domain
                || host
                    .strip_suffix(domain)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        }),
        Platform::Telemost => {
            host == "telemost.yandex.ru"
                && url.path().strip_prefix("/j/").is_some_and(|path| {
                    let number = path.strip_suffix('/').unwrap_or(path);
                    !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
                })
        }
    };
    if !matches || url.port().is_some() {
        return Err("meeting link does not match its platform".into());
    }
    Ok(meeting)
}

#[derive(Deserialize, Serialize)]
struct Job {
    meeting_id: String,
    platform: Platform,
    link: String,
    title: String,
    scheduled_start: String,
    expected_end: String,
}

trait Launcher: Send + Sync {
    fn launch(&self, id: &str, job: &Path, results: &Path) -> Result<()>;
    fn poll(&self, id: &str, job: &Path, result: &Path) -> Result<Poll>;
    fn cleanup(&self, id: &str) -> Result<()>;
}

enum Poll {
    Pending,
    Ready,
    Failed(String),
}

pub(super) struct Worker {
    config: Arc<WorkerConfig>,
    next_collect: Mutex<Instant>,
}

impl Worker {
    pub(super) fn open(config: WorkerConfig, packages: &Packages) -> Result<Self> {
        fs::create_dir_all(config.root.join("jobs"))?;
        fs::create_dir_all(config.root.join("results"))?;
        packages.connect()?.execute_batch(
            "CREATE TABLE IF NOT EXISTS meeting_worker_job (
                id TEXT PRIMARY KEY,
                schedule TEXT NOT NULL,
                state TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS meeting_worker_scope (
                id TEXT PRIMARY KEY REFERENCES meeting_worker_job(id),
                run TEXT NOT NULL
            );",
        )?;
        Ok(Self {
            config: Arc::new(config),
            next_collect: Mutex::new(Instant::now()),
        })
    }

    pub(super) async fn dispatch(
        &self,
        packages: &Packages,
        endpoint: &PluginEndpoint,
        host: &UserHost,
    ) -> Result<()> {
        let mut cursor = endpoint.cursor().await?;
        for command in endpoint.read_after(cursor, 16).await? {
            let run = &command.invocation().run;
            let scheduled = host.scheduled_meeting(run)?;
            let approved_at = scheduled.as_ref().and_then(|meeting| meeting.approved_at);
            let clock_offset = scheduled.as_ref().map_or(0, |_| host.clock.offset_ms());
            let scope = scheduled.map(|_| run.clone());
            let config = self.config.clone();
            let packages = packages.clone();
            let endpoint = endpoint.clone();
            cursor = tokio::task::spawn_blocking(move || -> Result<u64> {
                let mut db = packages.connect()?;
                let result = submit(
                    &config,
                    &db,
                    command.inputs(),
                    scope.as_ref(),
                    clock_offset,
                    approved_at,
                );
                let tx = db.transaction_with_behavior(Immediate)?;
                let outcome = match result {
                    Ok((id, schedule)) => {
                        tx.execute(
                            "INSERT OR IGNORE INTO meeting_worker_job VALUES (?1, ?2, 'pending')",
                            params![id, schedule],
                        )?;
                        if let Some(scope) = scope {
                            tx.execute(
                                "INSERT OR IGNORE INTO meeting_worker_scope VALUES (?1, ?2)",
                                params![id, scope.0],
                            )?;
                        }
                        NodeOutcome::Succeeded {
                            outputs: [("meeting_id".into(), Value::Text(id))].into(),
                        }
                    }
                    Err(err) => NodeOutcome::Failed {
                        message: err.to_string(),
                    },
                };
                if !endpoint.acknowledge_in(&tx, cursor, command.sequence())? {
                    return Err("meeting dispatcher lost its cursor".into());
                }
                endpoint.reply_in(&tx, &command, outcome)?;
                tx.commit()?;
                Ok(command.sequence())
            })
            .await??;
        }
        {
            let mut next = self.next_collect.lock().expect("meeting collect clock");
            if Instant::now() < *next {
                return Ok(());
            }
            *next = Instant::now() + Duration::from_secs(2);
        }
        self.collect(packages, endpoint, host).await
    }

    async fn collect(
        &self,
        packages: &Packages,
        endpoint: &PluginEndpoint,
        host: &UserHost,
    ) -> Result<()> {
        use futures_util::{StreamExt, stream};

        let store = packages.clone();
        let pending = tokio::task::spawn_blocking(move || -> Result<Vec<_>> {
            let db = store.connect()?;
            let mut stmt = db.prepare(
                "SELECT j.id, j.schedule, s.run FROM meeting_worker_job j
                 LEFT JOIN meeting_worker_scope s ON s.id=j.id
                 WHERE j.state='pending' ORDER BY j.id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await??;
        let finished = stream::iter(pending)
            .map(|(id, schedule, scope)| {
                let config = self.config.clone();
                tokio::task::spawn_blocking(move || {
                    let job = config.root.join("jobs").join(format!("{id}.json"));
                    let path = config.root.join("results").join(&id).join("meeting.json");
                    let result: Result<_> = match config.launcher.poll(&id, &job, &path) {
                        Ok(Poll::Pending) => return None,
                        Ok(Poll::Ready) => normalize(&id, &schedule, &path)
                            .map_err(|_| "finished without a valid package".into()),
                        Ok(Poll::Failed(reason)) => Err(reason.into()),
                        Err(_) => {
                            eprintln!("could not poll meeting worker ({id})");
                            return None;
                        }
                    };
                    Some((id, scope.map(RunId), result))
                })
            })
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await;
        for result in finished {
            let Some((id, scope, result)) = result? else {
                continue;
            };
            let state = match result {
                Ok(package) if package.status == Status::Complete => {
                    packages
                        .publish(endpoint.clone(), host.memory.clone(), package, scope)
                        .await?;
                    "complete"
                }
                Ok(_) => "partial",
                Err(err) => {
                    eprintln!("meeting worker failed ({id}): {err}");
                    "failed"
                }
            };
            let store = packages.clone();
            let launcher = self.config.launcher.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                store.connect()?.execute(
                    "UPDATE meeting_worker_job SET state=?2 WHERE id=?1",
                    params![id, state],
                )?;
                // Package publication is already durable; a cleanup failure
                // must not make this job publish a second time.
                if launcher.cleanup(&id).is_err() {
                    eprintln!("could not remove stopped meeting worker container ({id})");
                }
                Ok(())
            })
            .await??;
        }
        Ok(())
    }
}

fn submit(
    config: &WorkerConfig,
    db: &rusqlite::Connection,
    inputs: &Bindings,
    scope: Option<&RunId>,
    clock_offset: i64,
    approved_at: Option<i64>,
) -> Result<(String, String)> {
    let mut scheduled = meeting(inputs)?;
    scheduled.in_zone(config.zone);
    if let Some(approved_at) = approved_at {
        let delay =
            chrono::Duration::milliseconds(approved_at - scheduled.start.timestamp_millis());
        scheduled.start += delay;
        scheduled.end += delay;
    }
    let schedule = serde_json::to_string(&scheduled)?;
    let mut digest = Sha256::new();
    digest.update(config.root.as_os_str().as_encoded_bytes());
    digest.update([0]);
    digest.update(schedule.as_bytes());
    if let Some(scope) = scope {
        digest.update([0]);
        digest.update(scope.0.as_bytes());
    }
    let id = format!("meeting-{:x}", digest.finalize());
    let seen = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM meeting_worker_job WHERE id=?1)",
        [&id],
        |r| r.get::<_, bool>(0),
    )?;
    if !seen {
        let job_path = config.root.join("jobs").join(format!("{id}.json"));
        // The shared worker consumes real timestamps. The workspace retains its own timeline.
        let shift = chrono::Duration::milliseconds(clock_offset);
        write_json(
            &job_path,
            &Job {
                meeting_id: id.clone(),
                platform: scheduled.platform,
                link: scheduled.link,
                title: scheduled.title,
                scheduled_start: (scheduled.start - shift).to_rfc3339(),
                expected_end: (scheduled.end - shift).to_rfc3339(),
            },
            true,
        )?;
        config
            .launcher
            .launch(&id, &job_path, &config.root.join("results"))?;
    }
    Ok((id, schedule))
}

fn normalize(id: &str, schedule: &str, path: &Path) -> Result<MeetingPackage> {
    let scheduled: Meeting = serde_json::from_str(schedule)?;
    let mut package = MeetingPackage::read(path)?;
    if package.meeting_id() != id
        || package.meeting.platform != scheduled.platform
        || package.meeting.link != scheduled.link
        || package.meeting.title != scheduled.title
    {
        return Err("worker result does not match the meeting job".into());
    }
    package.meeting = scheduled;
    // Keep the worker's own result intact so its recovery metadata still matches.
    write_json(
        &path.with_file_name("meeting-scheduled.json"),
        &package,
        false,
    )?;
    Ok(package)
}

fn write_json(path: &Path, value: &impl Serialize, readable_by_worker: bool) -> Result<()> {
    write_atomically(path, readable_by_worker, |file| {
        serde_json::to_writer(&mut *file, value)?;
        file.write_all(b"\n")?;
        Ok(())
    })
}

fn write_atomically(
    path: &Path,
    readable_by_worker: bool,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<()> {
    let parent = path.parent().ok_or("missing meeting file parent")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    if readable_by_worker {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    #[cfg(not(unix))]
    let _ = readable_by_worker;
    write(file.as_file_mut())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|err| err.error)?;
    Ok(())
}

pub fn worker_routes_from_env() -> Result<axum::Router> {
    match (
        std::env::var_os("CYNOSURE_MEETING_WORKER_QUEUE"),
        std::env::var_os("CYNOSURE_MEETING_WORKER_TOKEN_FILE"),
    ) {
        (None, None) => Ok(axum::Router::new()),
        (Some(queue), Some(token_file)) => {
            let token = fs::read_to_string(token_file)?;
            worker_routes(Path::new(&queue), token.trim())
        }
        _ => Err("configure a meeting worker queue and token file together".into()),
    }
}

pub(crate) fn worker_routes(queue: &Path, token: &str) -> Result<axum::Router> {
    pull::router(pull::Queue::open(queue)?, token)
}

#[cfg(test)]
mod tests;
