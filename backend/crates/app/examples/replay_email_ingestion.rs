use std::sync::Arc;

use cynosure_app::Result;

const REPLAY_USAGE: &str = "Usage: replay_email_ingestion --live-chatgpt ARCHIVE --db PATH [--regular-day | --repeat-visibility | --retry-frontier ARCHIVE_ID]\n--repeat-visibility adds redacted counts and outcomes for newly researched deliveries only.\nRetry only the named failed original; on success run again without the retry flag to continue.";

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    let flag = args.next();
    if matches!(flag.as_deref(), Some("--help" | "-h")) && args.peek().is_none() {
        println!("{REPLAY_USAGE}");
        return Ok(());
    }
    if flag.as_deref() != Some("--live-chatgpt") {
        return Err(REPLAY_USAGE.into());
    }
    let archive = args.next().ok_or(REPLAY_USAGE)?;
    if args.next().as_deref() != Some("--db") {
        return Err(REPLAY_USAGE.into());
    }
    let db = args.next().ok_or(REPLAY_USAGE)?;
    let option = args.next();
    let repeat_visibility = option.as_deref() == Some("--repeat-visibility");
    let retry = match option.as_deref() {
        None | Some("--repeat-visibility" | "--regular-day") => None,
        Some("--retry-frontier") => Some(
            args.next()
                .filter(|id| !id.trim().is_empty())
                .ok_or(REPLAY_USAGE)?,
        ),
        _ => return Err(REPLAY_USAGE.into()),
    };
    if archive.trim().is_empty() || db.trim().is_empty() || args.next().is_some() {
        return Err(REPLAY_USAGE.into());
    }
    if std::env::var("CYNOSURE_LLM_PROVIDER").as_deref() != Ok("chatgpt") {
        return Err("live replay requires CYNOSURE_LLM_PROVIDER=chatgpt".into());
    }
    let model = cynosure_llm_client::ChatGptThink::from_env()
        .map_err(|_| "invalid ChatGPT model configuration")?;
    use cynosure_app::triage::replay::{self, REGULAR_DAY_MAX_STEPS};
    let report = if let Some(expected_id) = retry {
        replay::retry_frontier(
            archive.as_ref(),
            db.as_ref(),
            &expected_id,
            Arc::new(model),
            REGULAR_DAY_MAX_STEPS,
        )
        .await?
    } else if option.as_deref() == Some("--regular-day") {
        replay::run_regular_day(
            archive.as_ref(),
            db.as_ref(),
            Arc::new(model),
            REGULAR_DAY_MAX_STEPS,
        )
        .await?
    } else {
        replay::run_with_repeat_visibility(
            archive.as_ref(),
            db.as_ref(),
            Arc::new(model),
            REGULAR_DAY_MAX_STEPS,
            repeat_visibility,
        )
        .await?
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
