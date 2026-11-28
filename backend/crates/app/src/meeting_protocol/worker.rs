mod docker;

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
    plugin::{NodeKey, NodeRegistration},
    types::{Bindings, Type, Value},
};
use cynosure_plugin_channels::PluginEndpoint;
use rusqlite::{TransactionBehavior::Immediate, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    MeetingPackage,
    model::as_text,
    package::{Meeting, Platform, Status, timestamp},
    packages::Packages,
};
use crate::{Result, UserHost};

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
            launcher: Arc::new(docker::Docker::new(seccomp, options)?),
        })
    }
}

pub(crate) fn join_node() -> NodeKey {
    NodeKey {
        plugin: super::TRIGGER.into(),
        name: "join".into(),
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

#[derive(Serialize)]
struct Job<'a> {
    meeting_id: &'a str,
    platform: Platform,
    link: &'a str,
    title: &'a str,
    scheduled_start: String,
    expected_end: String,
}

trait Launcher: Send + Sync {
    fn launch(&self, id: &str, job: &Path, results: &Path) -> Result<()>;
    fn finished(&self, id: &str) -> Result<bool>;
    fn cleanup(&self, id: &str) -> Result<()>;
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
            let scope = host.scheduled_meeting_inputs(run)?.map(|_| run.clone());
            let config = self.config.clone();
            let packages = packages.clone();
            let endpoint = endpoint.clone();
            cursor = tokio::task::spawn_blocking(move || -> Result<u64> {
                let mut db = packages.connect()?;
                let result = submit(&config, &db, command.inputs(), scope.as_ref());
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
        let config = self.config.clone();
        let store = packages.clone();
        let finished = tokio::task::spawn_blocking(move || -> Result<_> {
            let db = store.connect()?;
            let mut stmt = db.prepare(
                "SELECT j.id, j.schedule, s.run FROM meeting_worker_job j
                 LEFT JOIN meeting_worker_scope s ON s.id=j.id
                 WHERE j.state='pending' ORDER BY j.id",
            )?;
            let mut jobs = Vec::new();
            for row in stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })? {
                let (id, schedule, run) = row?;
                if config.launcher.finished(&id)? {
                    let path = config.root.join("results").join(&id).join("meeting.json");
                    let result = normalize(&id, &schedule, &path);
                    jobs.push((id, run.map(RunId), result));
                }
            }
            Ok(jobs)
        })
        .await??;
        for (id, scope, result) in finished {
            let state = match result {
                Ok(package) if package.status == Status::Complete => {
                    packages
                        .publish(endpoint.clone(), host.memory.clone(), package, scope)
                        .await?;
                    "complete"
                }
                Ok(_) => "partial",
                Err(_) => {
                    eprintln!("meeting worker finished without a valid package ({id})");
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
) -> Result<(String, String)> {
    let mut scheduled = meeting(inputs)?;
    scheduled.in_zone(config.zone);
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
        write_json(
            &job_path,
            &Job {
                meeting_id: &id,
                platform: scheduled.platform,
                link: &scheduled.link,
                title: &scheduled.title,
                scheduled_start: scheduled.start.to_rfc3339(),
                expected_end: scheduled.end.to_rfc3339(),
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
    serde_json::to_writer(file.as_file_mut(), value)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|err| err.error)?;
    Ok(())
}

#[cfg(test)]
mod tests;
