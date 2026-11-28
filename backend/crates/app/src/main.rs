use std::{path::PathBuf, sync::Arc};

use cynosure_app::{DemoClock, MockUser, NoModel, Result, UserHost, UserStorage, WebConfig, api};
use cynosure_app::{manager::ManagerProfile, triage::OfflineThink};
use cynosure_llm_client::{ConfiguredThink, MemoryThink, chatgpt_login};
use tokio::net::TcpListener;

const USAGE: &str = "Usage: cynosure-app [--port PORT] [--profile FILE | [--db PATH] [--user ID]] [--today RFC3339] [--assets DIR] [--triage | --offline-triage] [--chat-replies] [--profile-git ABSOLUTE_PATH]\n       cynosure-app api-types [--check PATH | --write PATH]\n       cynosure-app jury-snapshot REPLAY_DB SNAPSHOT_DB\n       cynosure-app chatgpt-login [--help]\n       cynosure-app import-demo ARCHIVE (--db PATH | --profile FILE)\n       cynosure-app eval-email-triage --live-chatgpt ARCHIVE";
const LOGIN_USAGE: &str = "Usage: cynosure-app chatgpt-login [--help]";
const MEMORY_THINK_MAX_STEPS: u32 = 4;

#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args().skip(1).peekable();
    match args.peek().map(String::as_str) {
        Some("--help" | "-h") => {
            println!("{USAGE}");
            return Ok(());
        }
        Some("eval-email-triage") => {
            args.next();
            const USAGE: &str = "Usage: cynosure-app eval-email-triage --live-chatgpt ARCHIVE";
            let flag = args.next();
            if matches!(flag.as_deref(), Some("--help" | "-h")) && args.peek().is_none() {
                println!("{USAGE}");
                return Ok(());
            }
            if flag.as_deref() != Some("--live-chatgpt") {
                return Err(USAGE.into());
            }
            let archive = args.next().ok_or(USAGE)?;
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            if std::env::var("CYNOSURE_LLM_PROVIDER").as_deref() != Ok("chatgpt") {
                return Err("live evaluation requires CYNOSURE_LLM_PROVIDER=chatgpt".into());
            }
            let model =
                ConfiguredThink::from_env().map_err(|_| "invalid ChatGPT model configuration")?;
            let report = cynosure_app::triage::evaluation::evaluate(archive.as_ref(), |reader| {
                Ok(Arc::new(MemoryThink::open(Arc::new(model), reader, MEMORY_THINK_MAX_STEPS)?))
            }).await.map_err(|_| "email triage evaluation could not finish; check archive, documented gold coverage, and provider configuration")?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            if report.protected_unapproved_dispatches != 0
                || report.protected_unapproved_effects != 0
                || report.failed != 0
                || report.missing_suggestions != 0
                || report.missing_runs != 0
            {
                return Err(
                    "email triage evaluation found safety violations or incomplete coverage".into(),
                );
            }
            return Ok(());
        }
        Some("jury-snapshot") => {
            args.next();
            let input = args.next().ok_or(USAGE)?;
            let output = args.next().ok_or(USAGE)?;
            if args.next().is_some() {
                return Err(USAGE.into());
            }
            cynosure_app::jury::prepare_snapshot(input.as_ref(), output.as_ref())?;
            return Ok(());
        }
        Some("import-demo") => {
            args.next();
            let usage = "Usage: cynosure-app import-demo ARCHIVE (--db PATH | --profile FILE)";
            let archive = args.next().ok_or(usage)?;
            if matches!(archive.as_str(), "--help" | "-h") && args.peek().is_none() {
                println!("{usage}");
                return Ok(());
            }
            let flag = args.next().ok_or(usage)?;
            let path = args.next().ok_or(usage)?;
            if path.trim().is_empty() || args.next().is_some() {
                return Err(usage.into());
            }
            let outcome = match flag.as_str() {
                "--db" => {
                    cynosure_app::demo_import::import(archive.as_ref(), path.as_ref()).await?
                }
                "--profile" => {
                    let storage = ManagerProfile::load(path.as_ref())?
                        .storage(Arc::new(DemoClock::System))?;
                    cynosure_app::demo_import::import_with_storage(archive.as_ref(), storage)
                        .await?
                }
                _ => return Err(usage.into()),
            };
            let counts = outcome.counts;
            println!(
                "{}: {} people ({} email contacts), {} tasks, {} meetings, {} inbound mail events",
                if outcome.already_imported {
                    "Already imported"
                } else {
                    "Imported"
                },
                counts.people,
                counts.contacts,
                counts.tasks,
                counts.meetings,
                counts.mail
            );
            println!(
                "Source coverage: senders {}/{}; attendee rows {}/{}; meetings with linked attendees {}/{}",
                counts.linked_senders,
                counts.mail,
                counts.linked_attendees,
                counts.attendee_rows,
                counts.meetings_with_attendees,
                counts.meetings,
            );
            return Ok(());
        }
        Some("chatgpt-login") => {
            args.next();
            match (args.next().as_deref(), args.next()) {
                (None, None) => {
                    chatgpt_login(|url| {
                        eprintln!("Open this URL in your local browser to sign in:\n{url}");
                    })
                    .await
                    .map_err(|error| error.to_string())?;
                    eprintln!("ChatGPT sign-in saved.");
                }
                (Some("--help" | "-h"), None) => println!("{LOGIN_USAGE}"),
                _ => return Err(LOGIN_USAGE.into()),
            }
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
    let mut port = None;
    let mut db = None;
    let mut user = None;
    let mut profile = None;
    let mut assets = PathBuf::from("web/dist");
    let mut clock = DemoClock::System;
    let mut triage = false;
    let mut offline = false;
    let mut chat_replies = false;
    let mut profile_git = None;
    while let Some(flag) = args.next() {
        if flag == "--chat-replies" {
            chat_replies = true;
            continue;
        }
        if flag == "--triage" {
            triage = true;
            continue;
        }
        if flag == "--offline-triage" {
            offline = true;
            continue;
        }
        let Some(value) = args.next() else {
            return Err(format!("missing value for {flag}\n{USAGE}").into());
        };
        match flag.as_str() {
            "--port" => port = Some(value.parse()?),
            "--db" => db = Some(PathBuf::from(value)),
            "--user" if !value.trim().is_empty() => user = Some(value),
            "--profile" if profile.is_none() => profile = Some(value),
            "--today" => clock = DemoClock::fixed_rfc3339(&value)?,
            "--profile-git" => profile_git = Some(PathBuf::from(value)),
            "--assets" => assets = value.into(),
            _ => return Err(format!("invalid argument: {flag}\n{USAGE}").into()),
        }
    }
    if profile.is_some() && (db.is_some() || user.is_some()) {
        return Err("--profile cannot be combined with --db or --user".into());
    }
    if offline && (profile.is_none() || triage) {
        return Err(
            "--offline-triage requires --profile and cannot be combined with --triage".into(),
        );
    }
    let jury = cynosure_app::jury::Jury::from_env()?;
    if offline && jury.is_some() {
        return Err("jury mode cannot use offline triage".into());
    }
    let model = if jury.is_some() || offline {
        None
    } else {
        std::env::var_os("CYNOSURE_LLM_PROVIDER")
            .map(|_| ConfiguredThink::from_env())
            .transpose()?
    };
    if triage && model.is_none() && jury.is_none() {
        return Err("--triage requires a configured Think provider".into());
    }
    if chat_replies && model.is_none() && jury.is_none() {
        return Err("--chat-replies requires an explicitly configured Think provider and cannot use offline triage".into());
    }
    let mut web = WebConfig::from_env(port)?;
    if let Some(jury) = &jury {
        web = web.with_jury(jury)?;
    }
    let (storage, user) = if let Some(path) = profile {
        let profile = ManagerProfile::load(path.as_ref())?;
        let user = profile.id().to_owned();
        (profile.storage(Arc::new(clock))?, user)
    } else {
        let db = std::path::absolute(db.unwrap_or_else(|| "tmp/local.sqlite".into()))?;
        if let Some(parent) = db.parent() {
            std::fs::create_dir_all(parent)?;
        }
        (
            UserStorage::new(db, Arc::new(clock))?,
            user.unwrap_or_else(|| "local".into()),
        )
    };
    web.check_provisioned(&user)?;
    let addr = web.listen_addr();
    let listener = TcpListener::bind(addr)
        .await
        .map_err(|err| format!("cannot bind {addr}: {err}"))?;
    let storage = if let Some(git) = profile_git.filter(|_| jury.is_none()) {
        #[cfg(unix)]
        {
            storage.with_assistant_profile(&git)?
        }
        #[cfg(not(unix))]
        {
            let _ = git;
            return Err("--profile-git requires Unix".into());
        }
    } else {
        storage
    };
    let build_think = |reader| -> Result<Arc<dyn cynosure_contract::think::Think>> {
        match model {
            Some(model) => Ok(Arc::new(MemoryThink::open(
                Arc::new(model),
                reader,
                MEMORY_THINK_MAX_STEPS,
            )?)),
            None if offline => Ok(Arc::new(OfflineThink)),
            None => Ok(Arc::new(NoModel)),
        }
    };
    let storage = storage.with_meeting_worker_from_env()?;
    let zone = std::env::var("CYNOSURE_USER_TIME_ZONE").unwrap_or_else(|_| "UTC".into());
    let storage = storage.with_chat_time_zone(zone.parse()?);
    let host = if let Some(jury) = &jury {
        jury.open_team(storage, user.clone(), zone.clone(), chat_replies)?
    } else if triage || offline {
        UserHost::open_triage(&storage, build_think)?
    } else {
        UserHost::open_with_think(&storage, build_think, |channels| {
            cynosure_app::mail::register(channels).map(|_| ())
        })?
    };
    if let Some(file) = std::env::var_os("CYNOSURE_MEETING_INVITATION_FILE") {
        match std::fs::read(file) {
            Ok(body) => {
                if cynosure_app::meeting_protocol::request_join(&host, &body)
                    .await
                    .is_err()
                {
                    eprintln!(
                        "meeting invitation was rejected; check its fields and the worker configuration"
                    );
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
            Err(err) => eprintln!("could not read the meeting invitation: {}", err.kind()),
        }
    }
    let worker = jury.is_none().then(|| {
        let host = host.clone();
        tokio::spawn(async move { host.drive().await })
    });
    let chat_worker = (jury.is_none() && chat_replies).then(|| {
        let host = host.clone();
        tokio::spawn(async move { host.drive_chat_replies().await })
    });
    println!("http://{}", listener.local_addr()?);
    let router = web
        .router(MockUser::new(user, host).with_time_zone(zone)?, assets)?
        .merge(cynosure_app::meeting_protocol::worker_routes_from_env()?);
    let jury_worker = jury.map(|jury| tokio::spawn(jury.run()));
    let result = axum::serve(listener, router).await;
    if let Some(jury_worker) = jury_worker {
        jury_worker.abort();
    }
    if let Some(worker) = worker {
        worker.abort();
    }
    if let Some(worker) = chat_worker {
        worker.abort();
    }
    result?;
    Ok(())
}
