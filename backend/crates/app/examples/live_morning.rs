use std::path::Path;

use cynosure_app::{
    Result,
    live_morning::{self, MeetingTake},
};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [archive, port] => live_morning::run(Path::new(archive), parse_port(port)?).await,
        [flag, db, port] if flag == "--checkpoint" => {
            live_morning::run_checkpoint(Path::new(db), parse_port(port)?, None).await
        }
        [flag, db, port] if flag == "--published" => {
            live_morning::serve_published(Path::new(db), parse_port(port)?).await
        }
        [flag, db, git, port] if flag == "--published-live" => {
            live_morning::serve_published_live(Path::new(db), Path::new(git), parse_port(port)?).await
        }
        [flag, db, git, port, directory, seccomp] if flag == "--published-meetings" => {
            live_morning::serve_published_meetings(
                Path::new(db),
                Path::new(git),
                parse_port(port)?,
                Path::new(directory),
                Path::new(seccomp),
            ).await
        }
        [flag, db, port, package] if flag == "--checkpoint" => {
            let take = MeetingTake::load(Path::new(package))?;
            live_morning::run_checkpoint(Path::new(db), parse_port(port)?, Some(take)).await
        }
        [flag, archive, recording, port, package] if flag == "--shoot" => {
            let take = MeetingTake::load(Path::new(package))?;
            live_morning::run_shoot(
                Path::new(archive),
                Path::new(recording),
                parse_port(port)?,
                take,
            )
            .await
        }
        _ => Err("use just live-morning, just live-morning-checkpoint, just serve-published-morning, just serve-published-morning-live, just serve-published-morning-meetings, or just demo-shoot".into()),
    }
}

fn parse_port(arg: &std::ffi::OsStr) -> Result<u16> {
    Ok(arg.to_str().ok_or("invalid port")?.parse()?)
}
