use std::path::Path;

use rusqlite::{Connection, OpenFlags};

use crate::{Result, demo_starters};

fn open(path: &Path) -> Result<Connection> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?)
}

pub(super) fn validate(path: &Path) -> Result<()> {
    if !demo_starters::is_regular_day(path)? {
        return Err("jury snapshot requires a regular-day replay".into());
    }
    let ready: bool = open(path)?.query_row(
        "SELECT released > 0 AND released = (SELECT count(*) FROM mail_ingestion_v1)
            AND NOT EXISTS (SELECT 1 FROM mail_ingestion_v1 WHERE status <> 'applied')
            AND NOT EXISTS (SELECT 1 FROM mail_ingestion_recovery_v1 WHERE settled = 0)
            AND EXISTS (SELECT 1 FROM chat_current
                WHERE json_extract(message, '$.body.kind')='morning'
                  AND CAST(json_extract(message, '$.at_ms') AS INTEGER) BETWEEN 1796850000000 AND 1796936399999)
         FROM demo_mail_replay_v1 WHERE singleton=1",
        [],
        |row| row.get(0),
    )?;
    if !ready {
        return Err(
            "jury snapshot requires settled replay and a published 10 December morning".into(),
        );
    }
    Ok(())
}

/// Freeze an existing replay and its published digest, including committed WAL
/// frames. The output is a standalone private file with no live writers.
pub fn prepare_snapshot(replay: &Path, output: &Path) -> Result<()> {
    validate(replay)?;
    let output = std::path::absolute(output)?;
    let parent = output.parent().ok_or("invalid snapshot destination")?;
    let stage = tempfile::NamedTempFile::new_in(parent)?;
    let path = stage.path().to_str().ok_or("invalid snapshot path")?;
    open(replay)?.execute("VACUUM INTO ?1", [path])?;
    validate(stage.path())?;
    stage.as_file().sync_all()?;
    #[cfg(unix)]
    let sidecar = crate::workflow_repo::copy_if_present(replay, &output)?;
    if let Err(err) = stage.persist_noclobber(output) {
        #[cfg(unix)]
        if let Some(sidecar) = sidecar {
            let _ = std::fs::remove_dir_all(sidecar);
        }
        return Err(err.into());
    }
    Ok(())
}
