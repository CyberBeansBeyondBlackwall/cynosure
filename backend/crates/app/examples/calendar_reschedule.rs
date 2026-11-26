//! Offline loopback demo. Only mail interpretation is supplied as a fixture.
//!
//! From the repo root, run `just build-web` and import a local archive with
//! `just import-demo ARCHIVE DB`. Then run:
//!
//! ```text
//! cargo run --manifest-path backend/Cargo.toml --locked -p cynosure-app --example calendar_reschedule -- --offline DB MAIL_ID 0 TOPIC ORIGINAL_DAY_RFC3339 NEW_START_RFC3339
//! ```
//!
//! Use the imported UTC+03:00 offset, with midnight for ORIGINAL_DAY. Port 0
//! selects a free loopback port. Rerunning with the same DB and mail selection
//! resumes the run. Use a fresh import for another walkthrough of the same mail.
//! The imported ICS is untouched: moves and simulated mail responses are kept
//! in local SQLite history, which supplies the current schedule to calendar nodes.
//! No model or external service is contacted.
use std::{net::Ipv4Addr, path::PathBuf, sync::Arc};

use cynosure_app::{
    DemoClock, MockUser, Result, UserHost, UserStorage, calendar_reschedule, router,
};
use cynosure_contract::{
    ContractFuture,
    think::{Think, ThinkRequest},
    types::Value,
};
use tokio::net::TcpListener;

struct OfflineInterpretation(Value);
impl Think for OfflineInterpretation {
    fn think(&self, _: ThinkRequest) -> ContractFuture<'_, Value> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [flag, db, mail, port, topic, original, proposed] = args.as_slice() else {
        return Err(
            "expected --offline DB MAIL_ID PORT TOPIC ORIGINAL_DAY_RFC3339 NEW_START_RFC3339"
                .into(),
        );
    };
    if flag != "--offline" {
        return Err("explicit --offline required".into());
    }
    let storage = UserStorage::new(db, Arc::new(DemoClock::System))?.with_calendar_reschedule();
    let interpretation = Value::Record(
        [
            ("topic".into(), Value::Text(topic.clone())),
            ("original_day".into(), Value::Time(original.clone())),
            ("new_start".into(), Value::Time(proposed.clone())),
        ]
        .into(),
    );
    let host = UserHost::open(
        &storage,
        Arc::new(OfflineInterpretation(interpretation)),
        |_| Ok(()),
    )?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port.parse::<u16>()?)).await?;
    calendar_reschedule::start_imported_mail(&host, mail).await?;
    let app = router(
        MockUser::new("local".into(), host.clone()).with_time_zone("Europe/Moscow".into())?,
        PathBuf::from("web/dist"),
    );
    tokio::spawn(async move { host.drive().await });
    println!("http://{}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}
