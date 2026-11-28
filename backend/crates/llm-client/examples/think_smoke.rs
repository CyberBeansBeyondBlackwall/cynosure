use std::process::ExitCode;

use cynosure_contract::{
    channel::{InvocationId, InvocationRef, RunId},
    think::{Think, ThinkRequest, ThinkSpec},
    types::{Type, Value},
};
use cynosure_llm_client::ConfiguredThink;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    if std::env::args().skip(1).ne(["--live".to_owned()]) {
        eprintln!("Pass --live to make a real request using the configured provider.");
        return ExitCode::FAILURE;
    }
    match smoke().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

async fn smoke() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let client = ConfiguredThink::from_env()?;
    let result = client
        .think(ThinkRequest {
            assistant_name: None,
            invocation: InvocationRef {
                run: RunId("manual-smoke".into()),
                invocation: InvocationId("synthetic-color".into()),
            },
            spec: ThinkSpec {
                effort: None,
                task: "Does the fictional note mention the color blue? Return true or false."
                    .into(),
                inputs: [("note".into(), Type::Text)].into(),
                response: Type::Bool,
            },
            inputs: [("note".into(), Value::Text("Use the blue folder.".into()))].into(),
        })
        .await?;
    if result != Value::Bool(true) {
        return Err("model did not return the expected synthetic value".into());
    }
    println!("Structured Think returned true for the synthetic note.");
    Ok(())
}
