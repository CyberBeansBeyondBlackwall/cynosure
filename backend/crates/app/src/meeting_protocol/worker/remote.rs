use std::{
    collections::HashMap,
    fs,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

use reqwest::{Client, Response, StatusCode, Url, header::HeaderValue};
use serde::Deserialize;

use super::{Launcher, MeetingPackage, Poll, Status, write_json};
use crate::Result;

const FIRST_POLL: Duration = Duration::from_secs(2);
const MAX_POLL: Duration = Duration::from_secs(30);

pub(super) struct Remote {
    client: Client,
    jobs: Url,
    authorization: HeaderValue,
    polling: Mutex<HashMap<String, Tracking>>,
}

#[derive(Clone)]
struct Tracking {
    remote_id: Option<String>,
    state: Option<State>,
    next: Instant,
    delay: Duration,
}

impl Tracking {
    fn new() -> Self {
        Self {
            remote_id: None,
            state: None,
            next: Instant::now(),
            delay: FIRST_POLL,
        }
    }
}

#[derive(Deserialize)]
struct Accepted {
    id: String,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum State {
    Queued,
    Joining,
    InCall,
    Transcribing,
    Complete,
    Partial,
    Failed,
}

#[derive(Deserialize)]
struct JobStatus {
    state: State,
    reason: Option<String>,
}

impl Remote {
    pub(super) fn new(url: &str, token: &str) -> Result<Self> {
        let url = Url::parse(url).map_err(|_| "invalid meeting worker URL")?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.has_host()
            || url.path() != "/"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("meeting worker URL must be an HTTP(S) origin".into());
        }
        if token.is_empty() || token.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return Err("meeting worker bearer token is empty or malformed".into());
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))?;
        authorization.set_sensitive(true);
        Ok(Self {
            client: Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .timeout(Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()?,
            jobs: url.join("jobs")?,
            authorization,
            polling: Mutex::new(HashMap::new()),
        })
    }

    async fn advance(&self, tracking: &mut Tracking, job: &Path, result: &Path) -> Result<Poll> {
        if tracking.remote_id.is_none() {
            let response = self
                .client
                .post(self.jobs.clone())
                .header("Authorization", self.authorization.clone())
                .header("Content-Type", "application/json")
                .body(fs::read(job)?)
                .send()
                .await?;
            if matches!(
                response.status(),
                StatusCode::BAD_REQUEST
                    | StatusCode::CONFLICT
                    | StatusCode::PAYLOAD_TOO_LARGE
                    | StatusCode::UNPROCESSABLE_ENTITY
            ) {
                return Ok(Poll::Failed(format!(
                    "job submission returned HTTP {}",
                    response.status().as_u16()
                )));
            }
            if response.status() != StatusCode::ACCEPTED {
                return Err(format!(
                    "expected HTTP 202 from worker, got {}",
                    response.status().as_u16()
                )
                .into());
            }
            let accepted: Accepted = serde_json::from_slice(&read_body(response, 4096).await?)?;
            if accepted.id.is_empty()
                || accepted.id.len() > 96
                || !accepted
                    .id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            {
                return Ok(Poll::Failed("worker returned an invalid job ID".into()));
            }
            tracking.remote_id = Some(accepted.id);
            return Ok(Poll::Pending);
        }
        let remote_id = tracking.remote_id.as_deref().expect("submitted job");
        let mut url = self.jobs.clone();
        url.path_segments_mut()
            .expect("worker HTTP origin has a mutable path")
            .push(remote_id);
        let response = self
            .client
            .get(url.clone())
            .header("Authorization", self.authorization.clone())
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(Poll::Failed(
                "accepted job no longer exists on the worker".into(),
            ));
        }
        let status: JobStatus =
            serde_json::from_slice(&read_body(response.error_for_status()?, 4096).await?)?;
        if tracking.state != Some(status.state) {
            tracking.state = Some(status.state);
            tracking.delay = FIRST_POLL;
        }
        let expected = match status.state {
            State::Complete => Status::Complete,
            State::Partial => Status::Partial,
            State::Failed => {
                let reason = status.reason.unwrap_or_default();
                let safe_code = !reason.is_empty()
                    && reason.len() <= 64
                    && reason
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
                return Ok(Poll::Failed(if safe_code {
                    reason
                } else {
                    "remote job failed".into()
                }));
            }
            _ => return Ok(Poll::Pending),
        };
        url.path_segments_mut()
            .expect("worker HTTP origin has a mutable path")
            .push("package");
        let response = self
            .client
            .get(url)
            .header("Authorization", self.authorization.clone())
            .send()
            .await?;
        let bytes = read_body(response.error_for_status()?, 4 * 1024 * 1024).await?;
        let package = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| MeetingPackage::parse(text).ok());
        let Some(package) = package.filter(|package| package.status == expected) else {
            return Ok(Poll::Failed(
                "worker returned an invalid package or mismatched status".into(),
            ));
        };
        fs::create_dir_all(result.parent().ok_or("missing package directory")?)?;
        write_json(result, &package, false)?;
        Ok(Poll::Ready)
    }
}

impl Launcher for Remote {
    fn launch(&self, _id: &str, _job: &Path, _results: &Path) -> Result<()> {
        // The dispatcher commits the pending job first. POST can then be replayed
        // after a lost response or a stand restart without losing approval.
        Ok(())
    }

    fn poll(&self, id: &str, job: &Path, result: &Path) -> Result<Poll> {
        if result.is_file() {
            return Ok(Poll::Ready);
        }
        let mut tracking = {
            let mut jobs = self.polling.lock().expect("meeting worker polling state");
            let tracking = jobs.entry(id.into()).or_insert_with(Tracking::new);
            if Instant::now() < tracking.next {
                return Ok(Poll::Pending);
            }
            // Claim this poll before dropping the lock, so a concurrent drive
            // cannot issue another request while we are waiting for a response.
            tracking.next = Instant::now() + MAX_POLL;
            tracking.clone()
        };
        let outcome =
            tokio::runtime::Handle::current().block_on(self.advance(&mut tracking, job, result));
        tracking.next = Instant::now() + tracking.delay;
        tracking.delay = (tracking.delay * 2).min(MAX_POLL);
        self.polling
            .lock()
            .expect("meeting worker polling state")
            .insert(id.into(), tracking);
        outcome
    }

    fn cleanup(&self, id: &str) -> Result<()> {
        self.polling
            .lock()
            .expect("meeting worker polling state")
            .remove(id);
        Ok(())
    }
}

async fn read_body(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit - bytes.len() {
            return Err("meeting worker response exceeds size limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
