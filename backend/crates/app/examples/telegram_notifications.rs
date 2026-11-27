use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    if std::env::args_os().nth(1).is_some() {
        eprintln!("Telegram worker takes no arguments; configure it through the environment");
        return ExitCode::FAILURE;
    }
    match cynosure_app::telegram::run_from_env().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
