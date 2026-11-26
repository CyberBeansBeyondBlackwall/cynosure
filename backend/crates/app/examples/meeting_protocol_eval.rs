//! Explicit subscription-only run. Prints only aggregate counts and safe failures.
use std::{
    env,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use cynosure_app::{
    DemoClock, MockUser, Result, UserHost, UserStorage,
    api::{AskDecision, Decision, Inbox},
    meeting_protocol::{self, Protocol, Transcript},
    router,
};
use cynosure_contract::{
    ContractFuture,
    channel::RunId,
    think::{Think, ThinkRequest},
    types::Value,
};
use cynosure_flow_executor::Status;
use cynosure_llm_client::{ChatGptThink, ThinkError};
use tokio::net::TcpListener;

struct ReportModel {
    model: Arc<ChatGptThink>,
    error: Mutex<Option<String>>,
    repairs: AtomicUsize,
}
impl Think for ReportModel {
    fn think(&self, request: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async move {
            if request.inputs.contains_key("feedback") {
                self.repairs.fetch_add(1, Ordering::Relaxed);
            }
            let result = self.model.think(request).await;
            if let Err(err) = &result {
                let message = err
                    .downcast_ref::<ThinkError>()
                    .map_or_else(|| "unknown model failure".into(), ToString::to_string);
                *self.error.lock().expect("model failure lock") = Some(message);
                return Err("ChatGPT extraction failed".into());
            }
            result
        })
    }
}

#[tokio::main]
async fn main() {
    if let Err(error) = execute().await {
        eprintln!("meeting protocol evaluation: {error}");
        std::process::exit(1);
    }
}

async fn execute() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let Some(flag) = args.next() else {
        return Err("requires --allow-private-transcripts-to-chatgpt ARCHIVE".into());
    };
    let Some(archive) = args.next() else {
        return Err("missing archive".into());
    };
    if flag != "--allow-private-transcripts-to-chatgpt" || args.next().is_some() {
        return Err("requires exactly --allow-private-transcripts-to-chatgpt ARCHIVE".into());
    }
    if env::var("CYNOSURE_LLM_MODEL").as_deref() != Ok("gpt-6.2-sol")
        || env::var("CYNOSURE_LLM_REASONING_EFFORT").as_deref() != Ok("medium")
    {
        return Err("requires exact gpt-6.2-sol with medium reasoning effort".into());
    }
    let model = Arc::new(ChatGptThink::from_env()?);
    let transcripts = meeting_protocol::load_archive(Path::new(&archive))
        .map_err(|_| "cannot load five valid transcript members")?;
    let out = tempfile::Builder::new()
        .prefix("meeting-protocol-eval-")
        .tempdir_in("tmp")?
        .keep();
    println!(
        "provider=chatgpt model=gpt-6.2-sol effort=medium fallback=none local_artifacts={}",
        out.display()
    );
    let mut failed = false;
    for (i, transcript) in transcripts.iter().enumerate() {
        let i = i + 1;
        let model = Arc::new(ReportModel {
            model: model.clone(),
            error: Mutex::new(None),
            repairs: AtomicUsize::new(0),
        });
        let start = Instant::now();
        let result = run_case(&out, i, transcript, model.clone()).await;
        if let Err(err) = result {
            let reason = model.error.lock().expect("model failure lock");
            eprintln!(
                "meeting={i} segments={} case_elapsed_ms={} repairs={} failed={}",
                transcript.segment_count(),
                start.elapsed().as_millis(),
                model.repairs.load(Ordering::Relaxed),
                reason.as_deref().unwrap_or(err)
            );
            failed = true;
        }
    }
    if failed {
        return Err("one or more meetings failed".into());
    }
    Ok(())
}

async fn run_case(
    out: &Path,
    i: usize,
    transcript: &Transcript,
    model: Arc<ReportModel>,
) -> std::result::Result<(), &'static str> {
    let db = out.join(format!("{i}.db"));
    let storage = UserStorage::new(db, Arc::new(DemoClock::System)).map_err(|_| "storage setup")?;
    let host = meeting_protocol::open(&storage, model.clone()).map_err(|_| "host setup")?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|_| "loopback bind")?;
    let base = format!(
        "http://{}",
        listener.local_addr().map_err(|_| "loopback address")?
    );
    let user = MockUser::new("meeting-evaluator".into(), host.clone());
    let app = router(user, PathBuf::from("web/dist"));
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let driver = tokio::spawn({
        let host = host.clone();
        async move {
            host.drive().await;
        }
    });
    let result = async {
        let client = reqwest::Client::builder().no_proxy().build().map_err(|_| "local HTTP client")?;
        let (run, published) = meeting_protocol::meeting_ended(&host, transcript).await.map_err(|_| "meeting-ended trigger")?;
        let (draft, inbox) = wait_draft(&host, &client, &base, &run, None).await?;
        let elapsed = published.elapsed().as_millis();
        save(out, i, "draft", &draft)?;
        let draft_repairs = model.repairs.load(Ordering::Relaxed);
        println!("meeting={i} segments={} trigger_to_draft_ms={elapsed} repairs={draft_repairs} decisions={} tasks={} questions={} unknown_owners={} unknown_deadlines={} conditional_deadlines={} condition_only_deadlines={}", transcript.segment_count(), draft.decisions.len(), draft.tasks.len(), draft.questions.len(), draft.tasks.iter().filter(|t| t.owner.is_none()).count(), draft.tasks.iter().filter(|t| t.date.is_none() && t.timing.is_none()).count(), draft.tasks.iter().filter(|t| t.condition.is_some()).count(), draft.tasks.iter().filter(|t| t.condition.is_some() && t.timing.is_none() && t.date.is_none()).count());
        // Deterministic evaluation comment, independent of ground truth. No
        // automated content or mail acceptance in the private evaluation.
        if i == 3 {
            let card = &inbox.asks[0];
            let start = Instant::now();
            client.post(format!("{base}/api/decisions")).json(&Decision::Ask {token: card.token.clone(), decision: AskDecision::Comment { text: "Сократи формулировки; сохрани все поручения, условия и ссылки на источники.".into() }}).send().await.map_err(|_| "post comment")?.error_for_status().map_err(|_| "comment not accepted")?;
            let (revised, next) = wait_draft(&host, &client, &base, &run, Some(&card.token)).await?;
            let ms = start.elapsed().as_millis();
            save(out, i, "revised", &revised)?;
            println!("meeting={i} comment_to_new_draft_ms={ms} repairs={} new_token=true text_changed={} revised_decisions={} revised_tasks={} revised_questions={} mail_approvals={}", model.repairs.load(Ordering::Relaxed) - draft_repairs, card.draft.text != next.asks[0].draft.text, revised.decisions.len(), revised.tasks.len(), revised.questions.len(), next.approvals.len());
        }
        Ok(())
    }.await;
    driver.abort();
    server.abort();
    let _ = driver.await;
    let _ = server.await;
    result
}

fn save(
    out: &Path,
    i: usize,
    label: &str,
    protocol: &Protocol,
) -> std::result::Result<(), &'static str> {
    std::fs::write(
        out.join(format!("{i}-{label}.json")),
        serde_json::to_vec_pretty(protocol).map_err(|_| "encode private artifact")?,
    )
    .map_err(|_| "write private artifact")
}

async fn wait_draft(
    host: &UserHost,
    client: &reqwest::Client,
    base: &str,
    run: &RunId,
    previous: Option<&str>,
) -> std::result::Result<(Protocol, Inbox), &'static str> {
    tokio::time::timeout(Duration::from_secs(300), async {
        loop {
            // The subscription loop may not have created the run on the first poll.
            if let Ok(Status::Failed { message }) = host.status(run).await {
                // The workflow journal can carry failure detail. Emit only fixed stage labels.
                return Err(match message.as_str() {
                    "meeting protocol step failed: prepare" => "prepare stage failed",
                    "meeting protocol step failed: render" => {
                        "grounded draft rejected before review"
                    }
                    _ => "workflow failed before draft",
                });
            }
            if let Ok(Some(protocol)) = meeting_protocol::pending_protocol(host, run).await {
                let inbox: Inbox = client
                    .get(format!("{base}/api/inbox"))
                    .send()
                    .await
                    .map_err(|_| "get inbox")?
                    .error_for_status()
                    .map_err(|_| "inbox error")?
                    .json()
                    .await
                    .map_err(|_| "decode inbox")?;
                if inbox.asks.len() == 1 && previous != Some(inbox.asks[0].token.as_str()) {
                    return Ok((protocol, inbox));
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .map_err(|_| "timed out before draft")?
}
