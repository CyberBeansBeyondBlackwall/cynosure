use std::process::ExitCode;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if std::env::args_os().len() != 1 {
        eprintln!("Usage: cynosure-chatgpt-login");
        return ExitCode::FAILURE;
    }
    match cynosure_llm_client::chatgpt_login(|url| {
        eprintln!("Open this URL in your local browser to sign in:\n{url}")
    })
    .await
    {
        Ok(()) => {
            eprintln!("ChatGPT sign-in saved.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
