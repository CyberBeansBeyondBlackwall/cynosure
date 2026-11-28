//! Offline bootstrap of the documented demo archive format.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Seek},
    path::Path,
    sync::Arc,
};

use cynosure_base_types::ComponentCatalog;
use cynosure_contract::{
    slot::{Slot, SlotChange},
    types::{Bindings, ComponentDescription, Type, Value},
};
use cynosure_memory_store::MemoryStore;
use sha2::{Digest, Sha256};
use time::{
    Date, OffsetDateTime, PrimitiveDateTime, UtcOffset, format_description::well_known::Rfc3339,
    macros::format_description,
};
use zip::ZipArchive;

use crate::{DemoClock, Result, UserStorage, mail};

pub const PROFILE_SOURCE: &str = "demo:leader_profile.md";
const NAMESPACE: &str = "demo-import";
pub(crate) const CONTACT_SLOT: &str = "corporate";
const STARTED: &str = "demo:import:v1:started";
const COMPLETE: &str = "demo:import:v1:complete";
const RECOVERY: &str = "incomplete demo import; use a fresh DB or restore the pre-import backup (do not remove markers)";
const MAX_MEMBER: u64 = 16 * 1024 * 1024;
pub(crate) const MOSCOW: UtcOffset = time::macros::offset!(+03:00);

pub(crate) fn register_components(catalog: &mut ComponentCatalog) -> Result<()> {
    for (name, fields) in [
        (
            "Person",
            &[
                ("name", Type::Text),
                ("position", Type::Text),
                ("role_for_leader", Type::Text),
                ("reports_to", Type::Text),
            ][..],
        ),
        ("Task", &[("title", Type::Text), ("status", Type::Text)][..]),
        (
            "Meeting",
            &[
                ("summary", Type::Text),
                ("start", Type::Time),
                ("end", Type::Time),
            ][..],
        ),
    ] {
        catalog.register(ComponentDescription {
            name: name.into(),
            fields: fields
                .iter()
                .map(|(key, ty)| ((*key).into(), ty.clone()))
                .collect(),
        })?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub people: usize,
    pub contacts: usize,
    pub tasks: usize,
    pub meetings: usize,
    pub mail: usize,
    pub linked_senders: usize,
    pub attendee_rows: usize,
    pub linked_attendees: usize,
    pub meetings_with_attendees: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub counts: Counts,
    pub already_imported: bool,
}

#[derive(Default)]
struct Plan {
    sources: BTreeMap<String, String>,
    changes: Vec<PlannedSlot>,
    inbound: Vec<Value>,
    counts: Counts,
    mailboxes: BTreeSet<String>,
    directory: BTreeMap<String, String>,
}

#[derive(serde::Serialize)]
struct PlannedSlot {
    source: String,
    key: String,
    name: String,
    type_id: &'static str,
    fields: Bindings,
    reference: Option<(&'static str, String)>,
}

impl PlannedSlot {
    fn write(self, memory: &MemoryStore) -> Result<()> {
        let entity = memory.reserve_entity(NAMESPACE, &self.key)?;
        let mut fields = self.fields;
        if let Some((field, key)) = self.reference {
            fields.insert(
                field.into(),
                Value::EntityRef(memory.reserve_entity(NAMESPACE, &key)?),
            );
        }
        memory.apply_trusted_slot(
            &self.source,
            SlotChange::Set {
                entity,
                name: self.name.as_str().try_into()?,
                slot: Slot {
                    type_id: self.type_id.into(),
                    value: Value::Record(fields),
                },
            },
        )?;
        Ok(())
    }
}

/// Parse and validate before touching the database. Never emit input values in errors.
pub async fn import(archive: &Path, db: &Path) -> Result<Outcome> {
    let storage = UserStorage::new(db, Arc::new(DemoClock::System))?;
    import_with_storage(archive, storage).await
}

pub async fn import_with_storage(archive: &Path, mut storage: UserStorage) -> Result<Outcome> {
    let plan = Plan::load(archive)?;
    plan.check_profile(&storage)?;
    let (_lock, db) = import_lock(&storage)?;
    storage.path = db;
    plan.commit(&storage, false).await
}

/// Import only validated profile, organization, calendar and task facts.
/// Does not open or require `inbox.csv`. Use a dedicated scoped replay DB;
/// the bulk mail import and static replay import cannot be mixed in one DB.
pub async fn import_static_with_storage(archive: &Path, storage: &UserStorage) -> Result<Outcome> {
    let plan = Plan::load_static(&mut open_archive(archive)?)?;
    plan.check_profile(storage)?;
    let (_lock, _) = import_lock(storage)?;
    plan.commit(storage, true).await
}

pub(crate) fn import_lock(storage: &UserStorage) -> Result<(File, std::path::PathBuf)> {
    let db = &storage.path;
    let parent = db.parent().ok_or("database path needs a parent")?;
    let leaf = db.file_name().ok_or("database path needs a file name")?;
    fs::create_dir_all(parent)?;
    let db = match fs::symlink_metadata(db) {
        Ok(_) => fs::canonicalize(db)?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::canonicalize(parent)?.join(leaf)
        }
        Err(err) => return Err(err.into()),
    };
    #[cfg(unix)]
    if let Ok(metadata) = fs::metadata(&db) {
        use std::os::unix::fs::MetadataExt;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err("import requires a regular DB file without hard links".into());
        }
    }
    // Use a separate lock inode: locking the database itself interferes with
    // SQLite on macOS. Keep the lock file so waiters always lock the same inode.
    let mut lock_path = db.as_os_str().to_owned();
    lock_path.push(".import-lock");
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.try_lock()
        .map_err(|_| "cannot lock import database; check for another importer")?;
    Ok((lock, db))
}

#[cfg(unix)]
pub(crate) fn trial_mail(path: &Path) -> Result<Vec<Value>> {
    Ok(Plan::load(path)?.inbound)
}

impl Plan {
    fn load(path: &Path) -> Result<Self> {
        let mut zip = open_archive(path)?;
        let mut plan = Self::load_static(&mut zip)?;
        for letter in Letter::load(&mut zip)? {
            let source = plan.source("inbox.csv", &letter.id, letter.original)?;
            if let Some(target) = plan.mailbox(&source, &letter.sender) {
                plan.link(
                    &source,
                    &identity("mail-source", &letter.id),
                    "sender".into(),
                    "ProfileSender",
                    [("evidence", text(&source))],
                    target,
                );
                plan.counts.linked_senders += 1;
            }
            plan.inbound.push(letter.value);
            plan.counts.mail += 1;
        }
        Ok(plan)
    }

    fn load_static(zip: &mut ZipArchive<File>) -> Result<Self> {
        let mut plan = Self::default();
        let profile = member(zip, "leader_profile.md")?;
        plan.sources.insert(PROFILE_SOURCE.into(), profile);
        let calendar_text = member(zip, "calendar.ics")?;
        let meetings = calendar::parse(&calendar_text)?;
        let org = member(zip, "org_structure.csv")?;
        let mut people = BTreeMap::new();
        let mut org_reader = csv::Reader::from_reader(org.as_bytes());
        let has_email = org_reader
            .headers()
            .map_err(|_| "org_structure.csv: invalid header")?
            .iter()
            .any(|h| h == "email");
        let mut columns = vec!["id", "name", "position", "role_for_leader", "reports_to"];
        if has_email {
            columns.push("email");
        }
        let mut explicit = BTreeMap::<String, Vec<(String, String)>>::new();
        for row in csv_rows(&org, "org_structure.csv", &columns)? {
            let id = identity("person", row.fields[0].as_str());
            let source = plan.source(
                "org_structure.csv",
                row.fields[0].as_str(),
                row.original.into(),
            )?;
            if row.fields[1].as_str().trim().is_empty()
                || people.insert(row.fields[1].clone(), id.clone()).is_some()
            {
                return Err("org_structure.csv: blank or ambiguous person name".into());
            }
            plan.set(
                &source,
                &id,
                ("person", "Person"),
                [
                    ("name", text(row.fields[1].as_str())),
                    ("position", text(row.fields[2].as_str())),
                    ("role_for_leader", text(row.fields[3].as_str())),
                    ("reports_to", text(row.fields[4].as_str())),
                ],
            );
            if let Some(email) = row.fields.get(5).and_then(|value| normalize_mailbox(value)) {
                explicit.entry(email).or_default().push((id, source));
            }
            plan.counts.people += 1;
        }
        for (email, rows) in explicit {
            if let [(id, source)] = rows.as_slice() {
                plan.directory.insert(email.clone(), id.clone());
                plan.set(
                    source,
                    id,
                    (CONTACT_SLOT, "Contact"),
                    [("email", text(&email))],
                );
                plan.set(
                    source,
                    id,
                    ("mailbox", "ProfileMailbox"),
                    [("email", text(&email))],
                );
                plan.counts.contacts += 1;
            }
        }
        let tasks = member(zip, "tasks.csv")?;
        for row in csv_rows(
            &tasks,
            "tasks.csv",
            &["id", "task", "owner", "due", "status"],
        )? {
            let id = identity("task", row.fields[0].as_str());
            let source = plan.source("tasks.csv", row.fields[0].as_str(), row.original.into())?;
            let owner = people
                .get(row.fields[2].as_str())
                .ok_or("tasks.csv: unknown owner")?;
            let due = Date::parse(
                row.fields[3].as_str(),
                format_description!("[year]-[month]-[day]"),
            )
            .map_err(|_| "tasks.csv: invalid due date")?
            .with_hms(0, 0, 0)?
            .assume_offset(MOSCOW);
            plan.set(
                &source,
                &id,
                ("assignment", "Assignment"),
                [("due", timestamp(due)?)],
            );
            plan.changes
                .last_mut()
                .expect("assignment was planned")
                .reference = Some(("owner", owner.clone()));
            plan.set(
                &source,
                &id,
                ("task", "Task"),
                [
                    ("title", text(row.fields[1].as_str())),
                    ("status", text(row.fields[4].as_str())),
                ],
            );
            plan.counts.tasks += 1;
        }
        for meeting in meetings {
            let source = plan.source("calendar.ics", &meeting.uid, meeting.original.into())?;
            let key = identity("meeting", &meeting.uid);
            let start = timestamp(meeting.start)?;
            let end = timestamp(meeting.end)?;
            plan.set(
                &source,
                &key,
                ("meeting", "Meeting"),
                [
                    ("summary", text(&meeting.summary)),
                    ("start", start.clone()),
                    ("end", end.clone()),
                ],
            );
            plan.set(
                &source,
                &key,
                ("profile_meeting", "ProfileMeeting"),
                [
                    ("title", text(&meeting.summary)),
                    ("start", start),
                    ("end", end),
                    ("about", text(&meeting.about)),
                ],
            );
            let mut seen = BTreeSet::new();
            for (index, address) in meeting.attendees.iter().enumerate() {
                plan.counts.attendee_rows += 1;
                if let Some(target) = plan.mailbox(&source, address) {
                    plan.counts.linked_attendees += 1;
                    if seen.insert(target.clone()) {
                        plan.link(
                            &source,
                            &key,
                            format!("attendee_{index}"),
                            "ProfileAttendee",
                            [],
                            target,
                        );
                    }
                }
            }
            plan.counts.meetings_with_attendees += usize::from(!seen.is_empty());
            plan.counts.meetings += 1;
        }
        Ok(plan)
    }

    fn source(&mut self, file: &'static str, key: &str, body: String) -> Result<String> {
        let id = source_id(file, key);
        if key.trim().is_empty() || self.sources.insert(id.clone(), body).is_some() {
            return Err(format!("{file}: blank or duplicate record ID").into());
        }
        Ok(id)
    }

    fn mailbox(&mut self, source: &str, address: &str) -> Option<String> {
        let email = normalize_mailbox(address)?;
        if let Some(key) = self.directory.get(&email) {
            return Some(key.clone());
        }
        let key = identity("mailbox", &email);
        if self.mailboxes.insert(email.clone()) {
            self.set(
                source,
                &key,
                ("mailbox", "ProfileMailbox"),
                [("email", text(&email))],
            );
            self.counts.contacts += 1;
        }
        Some(key)
    }

    fn link<const N: usize>(
        &mut self,
        source: &str,
        key: &str,
        slot: String,
        kind: &'static str,
        fields: [(&'static str, Value); N],
        target: String,
    ) {
        self.set(source, key, (slot, kind), fields);
        self.changes.last_mut().expect("link planned").reference = Some(("target", target));
    }

    fn set(
        &mut self,
        source: &str,
        key: &str,
        (name, type_id): (impl Into<String>, &'static str),
        fields: impl IntoIterator<Item = (&'static str, Value)>,
    ) {
        self.changes.push(PlannedSlot {
            source: source.into(),
            key: key.into(),
            name: name.into(),
            type_id,
            fields: fields
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
            reference: None,
        });
    }

    fn check_profile(&self, storage: &UserStorage) -> Result<()> {
        if let Some(instructions) = storage.instructions()
            && self.sources.get(PROFILE_SOURCE).map(String::as_str) != Some(instructions)
        {
            return Err(
                "archive profile does not match the configured manager instructions".into(),
            );
        }
        Ok(())
    }

    fn digest(&self, static_only: bool) -> Result<String> {
        let hash = Sha256::digest(serde_json::to_vec(&(
            &self.sources,
            &self.changes,
            &self.inbound,
        ))?);
        // Keep existing bulk fingerprints stable; a static DB must never
        // admit a subsequent bulk import, even when that inbox is empty.
        Ok(if static_only {
            format!("static:v1:{hash:x}")
        } else {
            format!("{hash:x}")
        })
    }

    async fn commit(self, storage: &UserStorage, static_only: bool) -> Result<Outcome> {
        let digest = self.digest(static_only)?;
        let memory = storage.open_memory()?;
        let reader = memory.reader();
        let started = reader.source(STARTED)?;
        let complete = reader.source(COMPLETE)?;
        match (started, complete) {
            (Some(a), Some(b)) if a == b => {
                if b != digest {
                    return Err(
                        "different demo data was already imported; use another database".into(),
                    );
                }
                return Ok(Outcome {
                    counts: self.counts,
                    already_imported: true,
                });
            }
            (None, None) => (),
            _ => return Err(RECOVERY.into()),
        }
        let endpoint = if static_only {
            None
        } else {
            Some(mail::register(&mut storage.open_channels()?)?)
        };
        memory.put_source(STARTED, &digest)?;
        for (id, original) in self.sources {
            memory.put_source(&id, &original).map_err(|_| RECOVERY)?;
        }
        for change in self.changes {
            change.write(&memory).map_err(|_| RECOVERY)?;
        }
        if let Some(endpoint) = endpoint {
            for value in self.inbound {
                endpoint
                    .publish_event(mail::RECEIVED.into(), None, value)
                    .await
                    .map_err(|_| RECOVERY)?;
            }
        }
        memory.put_source(COMPLETE, &digest).map_err(|_| RECOVERY)?;
        Ok(Outcome {
            counts: self.counts,
            already_imported: false,
        })
    }
}

fn open_archive(path: &Path) -> Result<ZipArchive<File>> {
    ZipArchive::new(File::open(path)?).map_err(|_| "invalid demo ZIP".into())
}

struct Letter {
    id: String,
    received_at: OffsetDateTime,
    sender: String,
    source: String,
    original: String,
    value: Value,
}

impl Letter {
    fn load(zip: &mut ZipArchive<File>) -> Result<Vec<Self>> {
        let inbox = member(zip, "inbox.csv")?;
        let mut seen = BTreeSet::new();
        csv_rows(&inbox, "inbox.csv", &mail::INPUT_FIELDS)?
            .into_iter()
            .map(|row| {
                // Never keep the raw row or evaluator columns, even in replay.
                let allowed: BTreeMap<_, _> = mail::INPUT_FIELDS
                    .into_iter()
                    .zip(row.fields.iter().map(String::as_str))
                    .collect();
                let id = allowed["id"];
                if id.trim().is_empty() || !seen.insert(id.to_owned()) {
                    return Err("inbox.csv: blank or duplicate record ID".into());
                }
                let received_at = PrimitiveDateTime::parse(
                    allowed["received"],
                    format_description!("[year]-[month]-[day] [hour]:[minute]"),
                )
                .map_err(|_| "inbox.csv: invalid received timestamp")?
                .assume_offset(MOSCOW);
                let source = source_id("inbox.csv", id);
                let original = serde_json::to_string_pretty(&allowed)?;
                let sender = allowed["from_email"].to_owned();
                let mut fields: Bindings =
                    allowed.iter().map(|(&k, &v)| (k.into(), text(v))).collect();
                fields.insert("received".into(), timestamp(received_at)?);
                fields.insert("source".into(), text(&source));
                Ok(Self {
                    id: id.to_owned(),
                    received_at,
                    sender,
                    source,
                    original,
                    value: Value::Record(fields),
                })
            })
            .collect()
    }
}

// Conservative bare addr-spec subset. Do not fold the local part, strip
// plus tags, infer from display names, or interpret URI query parameters.
pub(crate) fn normalize_mailbox(address: &str) -> Option<String> {
    let address = address.trim();
    let (local, domain) = address.split_once('@')?;
    if address.len() > 254
        || local.is_empty()
        || local.len() > 64
        || local.split('.').any(str::is_empty)
        || !local
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
        || !domain.contains('.')
        || !domain.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
    {
        return None;
    }
    Some(format!("{local}@{}", domain.to_ascii_lowercase()))
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}
fn timestamp(at: OffsetDateTime) -> Result<Value> {
    Ok(Value::Time(at.format(&Rfc3339)?))
}

fn source_id(file: &str, key: &str) -> String {
    format!("demo:{file}:{key}")
}
fn identity(kind: &str, key: &str) -> String {
    format!("{kind}:{key}")
}

pub(crate) fn member(zip: &mut ZipArchive<impl Read + Seek>, name: &'static str) -> Result<String> {
    let file = zip
        .by_name(name)
        .map_err(|_| format!("cannot open ZIP member {name}"))?;
    let mut body = String::new();
    if file.size() > MAX_MEMBER
        || file.take(MAX_MEMBER + 1).read_to_string(&mut body).is_err()
        || body.len() as u64 > MAX_MEMBER
    {
        return Err(format!("cannot read ZIP member {name} as bounded UTF-8").into());
    }
    Ok(body)
}

fn csv_rows<'a>(input: &'a str, file: &'static str, columns: &[&str]) -> Result<Vec<CsvRow<'a>>> {
    let mut reader = csv::Reader::from_reader(input.as_bytes());
    let header = reader
        .headers()
        .map_err(|_| format!("{file}: invalid header"))?;
    if header.iter().collect::<BTreeSet<_>>().len() != header.len() {
        return Err(format!("{file}: duplicate header").into());
    }
    let indexes = columns
        .iter()
        .map(|key| {
            header
                .iter()
                .position(|col| &col == key)
                .ok_or_else(|| format!("{file}: missing column {key}"))
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut rows = Vec::new();
    let mut record = csv::StringRecord::new();
    loop {
        let start = reader.position().byte() as usize;
        if !reader
            .read_record(&mut record)
            .map_err(|_| format!("{file}: invalid CSV record"))?
        {
            break;
        }
        let mut end = reader.position().byte() as usize;
        // The CSV reader may stop at CR, leaving LF for the next read.
        if input.as_bytes().get(end.saturating_sub(1)..end + 1) == Some(b"\r\n") {
            end += 1;
        }
        rows.push(CsvRow {
            fields: indexes.iter().map(|&i| record[i].to_owned()).collect(),
            original: input[start..end].trim_start_matches(['\r', '\n']),
        });
    }
    Ok(rows)
}

struct CsvRow<'a> {
    fields: Vec<String>,
    original: &'a str,
}

mod calendar;

pub(crate) fn is_internal_participant(event: &str, address: &str) -> Result<bool> {
    let meeting = calendar::event(event)?;
    let Some((_, domain)) = meeting
        .organizer
        .as_deref()
        .and_then(|value| value.rsplit_once('@'))
    else {
        return Ok(false);
    };
    Ok(!domain.is_empty()
        && meeting
            .attendees
            .iter()
            .any(|attendee| attendee.eq_ignore_ascii_case(address))
        && meeting.attendees.iter().all(|attendee| {
            attendee
                .rsplit_once('@')
                .is_some_and(|(_, other)| other.eq_ignore_ascii_case(domain))
        }))
}
mod replay;

pub use replay::{ReleasedLetter, ReplayIntake};

#[cfg(test)]
pub(crate) mod tests;
