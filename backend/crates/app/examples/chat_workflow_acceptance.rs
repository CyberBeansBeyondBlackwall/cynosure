#[cfg(unix)]
#[tokio::main]
async fn main() -> cynosure_app::Result<()> {
    const USAGE: &str = "Usage: just accept-chat-workflow --live-chatgpt ARCHIVE ABSOLUTE_GIT REQUEST MATCHING_INBOX_ID NONMATCHING_INBOX_ID\nRequires prior `just chatgpt-login`, CYNOSURE_LLM_MODEL, and approval to send the chat request and imported organization titles with mailbox-availability flags to ChatGPT. Set CYNOSURE_LLM_REASONING_EFFORT=medium if desired. Use the existing inbox IDs of a sender that should match and a sender that should not. The scratch database is temporary; review the printed proposal and type YES to run the post-approval check.";
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.as_slice() == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    let [flag, archive, git, request, matching_id, other_id] = args.as_slice() else {
        return Err(USAGE.into());
    };
    if flag != "--live-chatgpt" {
        return Err(USAGE.into());
    }
    cynosure_app::chat::accept_chat_mail_workflow(
        archive.as_ref(),
        git.as_ref(),
        request,
        matching_id,
        other_id,
    )
    .await
}

#[cfg(not(unix))]
fn main() -> cynosure_app::Result<()> {
    Err("local chat workflow acceptance requires Unix".into())
}
