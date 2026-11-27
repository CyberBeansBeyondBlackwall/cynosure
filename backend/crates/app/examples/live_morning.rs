use std::path::Path;

#[tokio::main]
async fn main() -> cynosure_app::Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (checkpoint, input, port) = match args.as_slice() {
        [archive, port] => (false, archive, port),
        [flag, checkpoint, port] if flag == "--checkpoint" => (true, checkpoint, port),
        _ => return Err("usage: just live-morning ARCHIVE [PORT] or just live-morning-checkpoint DB_COPY [PORT]".into()),
    };
    let port = port.to_str().ok_or("invalid port")?.parse()?;
    if checkpoint {
        cynosure_app::live_morning::run_checkpoint(Path::new(input), port).await
    } else {
        cynosure_app::live_morning::run(Path::new(input), port).await
    }
}
