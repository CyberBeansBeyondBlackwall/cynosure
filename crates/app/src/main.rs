use std::{net::Ipv4Addr, path::PathBuf, sync::Arc};

use cynosure_app::{DemoClock, MockUser, NoModel, Result, UserHost, UserStorage, api, router};
use tokio::net::TcpListener;

const USAGE: &str = "Usage: cynosure-app [--port PORT] [--db PATH] [--user ID] [--today RFC3339] [--assets DIR]\n       cynosure-app api-types [--check PATH | --write PATH]";

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    match args.peek().map(String::as_str) {
        Some("--help" | "-h") => {
            println!("{USAGE}");
            return Ok(());
        }
        Some("api-types") => {
            args.next();
            let generated = api::typescript();
            match args.next().as_deref() {
                None => print!("{generated}"),
                Some(flag @ ("--check" | "--write")) => {
                    let path = args.next().ok_or("missing output path")?;
                    if args.next().is_some() {
                        return Err(USAGE.into());
                    }
                    if flag == "--write" {
                        std::fs::write(path, generated)?;
                    } else if std::fs::read_to_string(&path)? != generated {
                        return Err(format!("{path} is stale; run just api-types").into());
                    }
                }
                _ => return Err(USAGE.into()),
            }
            return Ok(());
        }
        _ => (),
    }
    let mut port = 0;
    let mut db = PathBuf::from("tmp/local.sqlite");
    let mut user = String::from("local");
    let mut assets = PathBuf::from("web/dist");
    let mut clock = DemoClock::System;
    while let Some(flag) = args.next() {
        let Some(value) = args.next() else {
            return Err(format!("missing value for {flag}\n{USAGE}").into());
        };
        match flag.as_str() {
            "--port" => port = value.parse()?,
            "--db" => db = value.into(),
            "--user" if !value.trim().is_empty() => user = value,
            "--today" => clock = DemoClock::fixed_rfc3339(&value)?,
            "--assets" => assets = value.into(),
            _ => return Err(format!("invalid argument: {flag}\n{USAGE}").into()),
        }
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(|err| format!("cannot bind 127.0.0.1:{port}: {err}"))?;
    let db = std::path::absolute(db)?;
    if let Some(parent) = db.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let storage = UserStorage::new(db, Arc::new(clock))?;
    let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(()))?;
    let worker = tokio::spawn({
        let host = host.clone();
        async move { host.drive().await }
    });
    println!("http://{}", listener.local_addr()?);
    let result = axum::serve(listener, router(MockUser::new(user, host), assets)).await;
    worker.abort();
    result?;
    Ok(())
}
