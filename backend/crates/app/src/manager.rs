//! Trusted, process-local manager provisioning. Not an HTTP identity resolver.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use cynosure_contract::{
    clock::Clock,
    types::{Bindings, Value},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Result, UserStorage, mail, triage};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerProfile {
    id: String,
    database: PathBuf,
    instructions: String,
    triage: Policy,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Policy {
    Review,
    DelegateExact {
        mail: std::collections::BTreeMap<String, String>,
        recipient: String,
        message: String,
    },
}

impl ManagerProfile {
    pub fn load(path: &Path) -> Result<Self> {
        let mut profile: Self =
            serde_json::from_slice(&fs::read(path)?).map_err(|_| "invalid manager profile JSON")?;
        if profile.id.trim().is_empty()
            || profile.instructions.trim().is_empty()
            || profile.database.as_os_str().is_empty()
            || profile.database.file_name().is_none()
        {
            return Err("manager id, instructions and database file are required".into());
        }
        if let Policy::DelegateExact {
            mail: fields,
            recipient,
            message,
        } = &profile.triage
            && (fields.len() != mail::INPUT_FIELDS.len()
                || !mail::INPUT_FIELDS.iter().all(|key| {
                    fields
                        .get(*key)
                        .is_some_and(|value| !value.trim().is_empty())
                })
                || crate::DemoClock::fixed_rfc3339(&fields["received"]).is_err()
                || ![recipient.as_str(), &fields["from_email"], &fields["to"]]
                    .into_iter()
                    .all(|email| triage::address(email) && email.ends_with(".test"))
                || message.trim().is_empty())
        {
            return Err("exact local delegation requires a complete synthetic mail, literal .test addresses and fixed message".into());
        }
        profile.database = std::path::absolute(path)?
            .parent()
            .ok_or("missing profile directory")?
            .join(profile.database);
        Ok(profile)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn storage(self, clock: Arc<dyn Clock>) -> Result<UserStorage> {
        let fingerprint = format!(
            "v1:{:x}",
            Sha256::digest(serde_json::to_vec(&(
                &self.id,
                &self.instructions,
                &self.triage
            ))?)
        );
        UserStorage::profiled(
            self.database,
            clock,
            self.instructions,
            self.triage,
            fingerprint,
        )
    }
}

impl Policy {
    /// Exact match on *all* imported event fields, including source provenance.
    /// The importer derives the source ID from the row ID. No labels or model
    /// verdicts participate in authorization.
    pub(crate) fn delegation(&self, event: &Bindings) -> Option<Bindings> {
        let Self::DelegateExact {
            mail,
            recipient,
            message,
        } = self
        else {
            return None;
        };
        let source = format!("demo:inbox.csv:{}", mail["id"]);
        if event.len() != mail.len() + 1
            || event.get("source") != Some(&Value::Text(source))
            || !mail.iter().all(|(key, configured)| {
                let value = if key == "received" {
                    Value::Time(configured.clone())
                } else {
                    Value::Text(configured.clone())
                };
                event.get(key) == Some(&value)
            })
        {
            return None;
        }
        Some(
            [
                ("mail_id".into(), event["id"].clone()),
                ("subject".into(), event["subject"].clone()),
                ("original".into(), event["body"].clone()),
                ("to".into(), Value::Text(recipient.clone())),
                ("message".into(), Value::Text(message.clone())),
            ]
            .into(),
        )
    }
}

/// Check before opening any application state. Binding is transactional and
/// never adopts an initialized legacy DB, even if its profile prose matches.
pub(crate) fn check_database(path: &Path, fingerprint: Option<&str>) -> Result<Option<String>> {
    if fingerprint.is_some() {
        fs::create_dir_all(path.parent().ok_or("missing database directory")?)?;
    }
    match fs::metadata(path) {
        Ok(meta) if fingerprint.is_some() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.nlink() != 1 {
                    return Err("profile database must not have hard links".into());
                }
            }
            if !meta.is_file() {
                return Err("profile database must be a regular file".into());
            }
        }
        Ok(_) => (),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && fingerprint.is_none() => {
            return Ok(None);
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (),
        Err(err) => return Err(err.into()),
    }
    let flags = if fingerprint.is_some() {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
    } else {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let mut db = Connection::open_with_flags(path, flags)?;
    let binding_table = |db: &Connection| -> rusqlite::Result<bool> {
        db.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'app_manager_binding')",
            [],
            |r| r.get(0),
        )
    };
    let Some(fingerprint) = fingerprint else {
        if binding_table(&db)? {
            return Err("database requires its bound manager profile".into());
        }
        return Ok(None);
    };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let instance = if binding_table(&tx)? {
        let found: Option<(String, String)> = tx
            .query_row(
                "SELECT fingerprint, instance FROM app_manager_binding WHERE singleton = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match found {
            Some((bound, instance)) if bound == fingerprint => instance,
            _ => {
                return Err(
                    "database is bound to a different manager profile or configuration".into(),
                );
            }
        }
    } else {
        let initialized: bool =
            tx.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema)", [], |r| {
                r.get(0)
            })?;
        if initialized {
            return Err(
                "manager profile needs a fresh database; cannot adopt an existing unbound database"
                    .into(),
            );
        }
        tx.execute_batch("CREATE TABLE app_manager_binding (singleton INTEGER PRIMARY KEY CHECK (singleton = 1), fingerprint TEXT NOT NULL, instance TEXT NOT NULL)")?;
        let instance = uuid::Uuid::new_v4().to_string();
        tx.execute(
            "INSERT INTO app_manager_binding VALUES (1, ?1, ?2)",
            [fingerprint, &instance],
        )?;
        instance
    };
    tx.commit()?;
    Ok(Some(instance))
}
