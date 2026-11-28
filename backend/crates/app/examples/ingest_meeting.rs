//! Serve a local review of a complete package with scheduled meeting times.

use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use cynosure_app::{DemoClock, MockUser, Result, UserStorage, meeting_protocol, router};
use cynosure_flow_executor::{Error as FlowError, Status};
use cynosure_llm_client::ConfiguredThink;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<()> {
    const USAGE: &str = "Usage: just ingest-meeting MEETING.json [PORT]";
    let mut args = std::env::args().skip(1);
    let input = args.next().ok_or(USAGE)?;
    let port = args.next().map(|p| p.parse()).transpose()?.unwrap_or(0);
    if args.next().is_some() {
        return Err(USAGE.into());
    }

    let zone = std::env::var("CYNOSURE_USER_TIME_ZONE").unwrap_or_else(|_| "UTC".into());
    let mut package = meeting_protocol::MeetingPackage::read(Path::new(&input))?;
    package.in_zone(
        zone.parse()
            .map_err(|_| "expected an IANA CYNOSURE_USER_TIME_ZONE")?,
    );
    let think = Arc::new(ConfiguredThink::from_env()?);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()?;
    let assets = root.join("web/dist");
    let scratch = root.join("tmp");
    std::fs::create_dir_all(&scratch)?;
    let private = tempfile::Builder::new()
        .prefix("meeting-demo-")
        .tempdir_in(&scratch)?;
    let storage = UserStorage::new(
        private.path().join("meeting.sqlite"),
        Arc::new(DemoClock::System),
    )?;
    let host = meeting_protocol::open(&storage, think)?;
    let run = meeting_protocol::ingest_package(&host, package).await?;
    let user = MockUser::new("local-meeting-demo".into(), host.clone()).with_time_zone(zone)?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let driver = tokio::spawn({
        let host = host.clone();
        async move { host.drive().await }
    });
    let result = async {
        tokio::time::timeout(Duration::from_secs(200), async {
            loop {
                match host.status(&run).await {
                    Err(err)
                        if matches!(
                            err.downcast_ref::<FlowError>(),
                            Some(FlowError::MissingRun)
                        ) => {}
                    Err(err) => return Err(err),
                    Ok(Status::Completed { .. }) => return Ok(()),
                    Ok(Status::Failed { .. }) => {
                        return Err(
                            "meeting protocol could not be drafted; check the configured model"
                                .into(),
                        );
                    }
                    Ok(Status::AwaitingReply { .. })
                        if meeting_protocol::pending_protocol(&host, &run)
                            .await?
                            .is_some() =>
                    {
                        return Ok(());
                    }
                    Ok(_) => {}
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .map_err(|_| "timed out waiting for the meeting protocol draft")??;
        println!("http://{}", listener.local_addr()?);
        axum::serve(listener, router(user, assets)).await?;
        Ok(())
    }
    .await;
    driver.abort();
    result
}
