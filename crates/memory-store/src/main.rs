use std::{ffi::OsStr, path::Path, process::ExitCode};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [command, path] if command == OsStr::new("rebuild") => {
            if let Err(err) = cynosure_memory_store::rebuild(Path::new(path)) {
                eprintln!("{err}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        _ => {
            eprintln!("usage: cynosure-memory-store rebuild <absolute-user-db-path>");
            ExitCode::from(2)
        }
    }
}
