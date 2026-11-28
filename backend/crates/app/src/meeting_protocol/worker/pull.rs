use cynosure_contract::clock::Clock;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path as RoutePath, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::post,
};
use ring::hmac;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{Job, Launcher, MeetingPackage, Platform, Poll, write_atomically};
use crate::{DemoClock, Result};

const LEASE_MS: i64 = 90_000;
const PACKAGE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Queue {
    path: PathBuf,
    clock: Arc<dyn Clock>,
    copy_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Claim {
    lease: String,
    job: serde_json::Value,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Progress {
    Joining,
    InCall,
    Transcribing,
}

impl Progress {
    fn as_str(self) -> &'static str {
        match self {
            Self::Joining => "joining",
            Self::InCall => "in_call",
            Self::Transcribing => "transcribing",
        }
    }
}

#[derive(Deserialize)]
struct Heartbeat {
    progress: Progress,
}

#[derive(Deserialize)]
struct Failure {
    reason: String,
}

impl Queue {
    pub(super) fn open(path: &Path) -> Result<Self> {
        Self::with_clock(path, Arc::new(DemoClock::System))
    }

    pub(super) fn with_clock(path: &Path, clock: Arc<dyn Clock>) -> Result<Self> {
        let queue = Self {
            path: path.to_owned(),
            clock,
            copy_id: None,
        };
        let mut db = queue.connect()?;
        let tx = db.transaction_with_behavior(Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS meeting_capture (
                id TEXT PRIMARY KEY,
                ready_at INTEGER NOT NULL,
                job TEXT NOT NULL,
                lease TEXT,
                expires INTEGER,
                progress TEXT,
                package TEXT,
                failure TEXT,
                copy_id TEXT
            );",
        )?;
        let has_copy_id: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('meeting_capture') WHERE name='copy_id')",
            [],
            |row| row.get(0),
        )?;
        if !has_copy_id {
            tx.execute("ALTER TABLE meeting_capture ADD COLUMN copy_id TEXT", [])?;
        }
        tx.commit()?;
        Ok(queue)
    }

    pub(super) fn for_copy(mut self, copy_id: &str) -> Self {
        self.copy_id = Some(copy_id.to_owned());
        self
    }

    fn connect(&self) -> Result<Connection> {
        let db = Connection::open(&self.path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        Ok(db)
    }

    fn claim(&self, now: i64) -> Result<Option<Claim>> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(Immediate)?;
        let next: Option<(String, String)> = tx
            .query_row(
                "SELECT id, job FROM meeting_capture
             WHERE ready_at <= ?1 AND (expires IS NULL OR expires <= ?1)
               AND package IS NULL AND failure IS NULL
             ORDER BY ready_at, id LIMIT 1",
                [now],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((id, job)) = next else {
            return Ok(None);
        };
        let claim = Claim {
            lease: Uuid::new_v4().to_string(),
            job: serde_json::from_str(&job)?,
        };
        tx.execute(
            "UPDATE meeting_capture SET lease=?2, expires=?3, progress='joining' WHERE id=?1",
            params![id, claim.lease, now + LEASE_MS],
        )?;
        tx.commit()?;
        Ok(Some(claim))
    }

    fn heartbeat(&self, id: &str, lease: &str, now: i64, progress: Progress) -> Result<bool> {
        Ok(self.connect()?.execute(
            "UPDATE meeting_capture SET expires=?4, progress=?5
             WHERE id=?1 AND lease=?2 AND expires>?3 AND package IS NULL AND failure IS NULL",
            params![id, lease, now, now + LEASE_MS, progress.as_str()],
        )? == 1)
    }

    fn finish(&self, id: &str, lease: &str, now: i64, outcome: Outcome) -> Result<StatusCode> {
        let mut db = self.connect()?;
        let tx = db.transaction_with_behavior(Immediate)?;
        let Some((job, expires, package, failure)) = tx.query_row(
            "SELECT job, expires, package, failure FROM meeting_capture WHERE id=?1 AND lease=?2",
            params![id, lease],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?,
                      row.get::<_, Option<String>>(2)?, row.get::<_, Option<String>>(3)?)),
        ).optional()? else { return Ok(StatusCode::CONFLICT); };
        let (uploaded, reason) = match outcome {
            Outcome::Package(body, result) => {
                let job: Job = serde_json::from_str(&job)?;
                if result.meeting_id() != id
                    || result.meeting.link != job.link
                    || result.meeting.platform != job.platform
                    || result.meeting.title != job.title
                {
                    return Ok(StatusCode::UNPROCESSABLE_ENTITY);
                }
                (Some(body), None)
            }
            Outcome::Failure(reason) => (None, Some(reason)),
        };
        // An identical retry after a lost reply succeeds even after the lease expires.
        if package.is_some() || failure.is_some() {
            return Ok(if (package, failure) == (uploaded, reason) {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::CONFLICT
            });
        }
        if expires <= now {
            return Ok(StatusCode::CONFLICT);
        }
        tx.execute(
            "UPDATE meeting_capture SET package=?2, failure=?3 WHERE id=?1",
            params![id, uploaded, reason],
        )?;
        tx.commit()?;
        Ok(StatusCode::NO_CONTENT)
    }
}

impl Launcher for Queue {
    fn launch(&self, _id: &str, _job: &Path, _results: &Path) -> Result<()> {
        // The workspace commits its pending row before the collector makes it claimable.
        Ok(())
    }

    fn poll(&self, id: &str, input: &Path, result: &Path) -> Result<Poll> {
        if result.is_file() {
            return Ok(Poll::Ready);
        }
        let db = self.connect()?;
        let terminal: Option<(Option<String>, Option<String>)> = db
            .query_row(
                "SELECT package, failure FROM meeting_capture WHERE id=?1 AND copy_id IS ?2",
                params![id, self.copy_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match terminal {
            Some((Some(body), _)) => {
                fs::create_dir_all(result.parent().ok_or("missing result directory")?)?;
                write_atomically(result, false, |file| {
                    std::io::Write::write_all(file, body.as_bytes())?;
                    Ok(())
                })?;
                Ok(Poll::Ready)
            }
            Some((_, Some(reason))) => Ok(Poll::Failed(reason)),
            Some((None, None)) => Ok(Poll::Pending),
            None => {
                let raw = fs::read_to_string(input)?;
                let job: Job = serde_json::from_str(&raw)?;
                let start = super::timestamp("start", &job.scheduled_start)?.timestamp_millis();
                let warmup = if job.platform == Platform::Telemost {
                    45_000
                } else {
                    0
                };
                db.execute(
                    "INSERT OR IGNORE INTO meeting_capture (id, ready_at, job, copy_id) VALUES (?1, ?2, ?3, ?4)",
                    params![id, start - warmup, raw, self.copy_id],
                )?;
                Ok(Poll::Pending)
            }
        }
    }

    fn cleanup(&self, _id: &str) -> Result<()> {
        Ok(())
    }
}

enum Outcome {
    Package(String, MeetingPackage),
    Failure(String),
}

fn lease(headers: &HeaderMap) -> std::result::Result<String, StatusCode> {
    headers
        .get("x-meeting-lease")
        .and_then(|value| value.to_str().ok())
        .filter(|value| value.len() == 36 && Uuid::parse_str(value).is_ok())
        .map(str::to_owned)
        .ok_or(StatusCode::BAD_REQUEST)
}

fn internal_error() -> StatusCode {
    eprintln!("meeting worker queue operation failed");
    StatusCode::INTERNAL_SERVER_ERROR
}

async fn queue_call<T: Send + 'static>(
    queue: Queue,
    f: impl FnOnce(Queue, i64) -> Result<T> + Send + 'static,
) -> std::result::Result<T, StatusCode> {
    tokio::task::spawn_blocking(move || {
        let now = queue.clock.now_ms();
        f(queue, now)
    })
    .await
    .map_err(|_| internal_error())?
    .map_err(|_| internal_error())
}

async fn claim(State(queue): State<Queue>) -> std::result::Result<Response, StatusCode> {
    use axum::response::IntoResponse;
    Ok(
        match queue_call(queue, |queue, now| queue.claim(now)).await? {
            Some(claim) => Json(claim).into_response(),
            None => StatusCode::NO_CONTENT.into_response(),
        },
    )
}

async fn heartbeat(
    State(queue): State<Queue>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
    Json(body): Json<Heartbeat>,
) -> std::result::Result<StatusCode, StatusCode> {
    let lease = lease(&headers)?;
    Ok(
        if queue_call(queue, move |queue, now| {
            queue.heartbeat(&id, &lease, now, body.progress)
        })
        .await?
        {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::CONFLICT
        },
    )
}

async fn upload(
    State(queue): State<Queue>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
    body: String,
) -> std::result::Result<StatusCode, StatusCode> {
    let lease = lease(&headers)?;
    let package = MeetingPackage::parse(&body).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    if package.has_audio() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    queue_call(queue, move |queue, now| {
        queue.finish(&id, &lease, now, Outcome::Package(body, package))
    })
    .await
}

async fn failure(
    State(queue): State<Queue>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
    Json(body): Json<Failure>,
) -> std::result::Result<StatusCode, StatusCode> {
    let lease = lease(&headers)?;
    if !(1..=80).contains(&body.reason.len())
        || !body
            .reason
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    queue_call(queue, move |queue, now| {
        queue.finish(&id, &lease, now, Outcome::Failure(body.reason))
    })
    .await
}

pub(super) fn router(queue: Queue, token: &str) -> Result<Router> {
    if token.len() < 32
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("meeting worker token must contain at least 32 URL-safe characters".into());
    }
    let key = hmac::Key::new(hmac::HMAC_SHA256, token.as_bytes());
    let signature = hmac::sign(&key, &Sha256::digest(format!("Bearer {token}")));
    let auth = Arc::new((key, signature));
    Ok(Router::new()
        .route("/worker/meetings/claim", post(claim))
        .route("/worker/meetings/{id}/heartbeat", post(heartbeat))
        .route(
            "/worker/meetings/{id}/package",
            post(upload).layer(DefaultBodyLimit::max(PACKAGE_BYTES)),
        )
        .route("/worker/meetings/{id}/failure", post(failure))
        .layer(DefaultBodyLimit::max(4096))
        .with_state(queue)
        .layer(middleware::from_fn(move |req: Request, next: Next| {
            let auth = auth.clone();
            async move {
                use axum::response::IntoResponse;
                let mut headers = req.headers().get_all(header::AUTHORIZATION).iter();
                let value = headers.next().map_or(&[][..], |value| value.as_bytes());
                let digest = Sha256::digest(value);
                let matches = hmac::verify(&auth.0, &digest, auth.1.as_ref()).is_ok();
                let mut response = if matches && headers.next().is_none() {
                    next.run(req).await
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        [(header::WWW_AUTHENTICATE, "Bearer")],
                    )
                        .into_response()
                };
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    axum::http::HeaderValue::from_static("no-store"),
                );
                response
            }
        })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heartbeat_extends_lease_and_expired_attempts_cannot_finish() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("queue.sqlite");
        let queue = Queue::open(&path)?;
        queue.connect()?.execute(
            "INSERT INTO meeting_capture (id, ready_at, job) VALUES ('first', 100, '{}'), ('second', 300000, '{}')",
            [],
        )?;
        assert!(queue.claim(99)?.is_none());
        let original = queue.claim(100)?.unwrap();
        assert!(queue.heartbeat("first", &original.lease, 200, Progress::InCall)?);
        let queue = Queue::open(&path)?;
        assert!(queue.claim(100 + LEASE_MS)?.is_none());
        let retry = queue.claim(200 + LEASE_MS)?.unwrap();
        assert_ne!(original.lease, retry.lease);
        assert!(!queue.heartbeat(
            "first",
            &original.lease,
            201 + LEASE_MS,
            Progress::Transcribing
        )?);
        let finish = |lease| {
            queue.finish(
                "first",
                lease,
                201 + LEASE_MS,
                Outcome::Failure("worker_failed".into()),
            )
        };
        assert_eq!(finish(&original.lease)?, StatusCode::CONFLICT);
        assert_eq!(finish(&retry.lease)?, StatusCode::NO_CONTENT);
        assert_eq!(finish(&retry.lease)?, StatusCode::NO_CONTENT);
        assert!(queue.claim(201 + LEASE_MS)?.is_none());
        Ok(())
    }
}
