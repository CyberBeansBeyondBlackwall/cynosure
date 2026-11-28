use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::Path,
    sync::Mutex,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use cynosure_contract::think::ThinkUsage;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::ThinkError;

pub(super) struct Writer(Mutex<File>);

pub(super) struct Replay {
    entries: Mutex<HashMap<[u8; 32], VecDeque<Entry>>>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    version: u8,
    request: Value,
    response: Result<String, TransportError>,
    usage: Option<ThinkUsage>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TransportError {
    AuthRequired,
    AuthStore,
    AuthBusy,
    AuthData,
    AuthStatus(u16),
    Timeout,
    Transport,
    HttpStatus(u16),
    ResponseTooLarge,
}

impl TryFrom<&ThinkError> for TransportError {
    type Error = ThinkError;

    fn try_from(error: &ThinkError) -> Result<Self, Self::Error> {
        Ok(match *error {
            ThinkError::AuthRequired => Self::AuthRequired,
            ThinkError::AuthStore => Self::AuthStore,
            ThinkError::AuthBusy => Self::AuthBusy,
            ThinkError::AuthData => Self::AuthData,
            ThinkError::AuthStatus(status) => Self::AuthStatus(status),
            ThinkError::Timeout => Self::Timeout,
            ThinkError::Transport => Self::Transport,
            ThinkError::HttpStatus(status) => Self::HttpStatus(status),
            ThinkError::ResponseTooLarge => Self::ResponseTooLarge,
            _ => return Err(ThinkError::Recording),
        })
    }
}

impl From<TransportError> for ThinkError {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::AuthRequired => Self::AuthRequired,
            TransportError::AuthStore => Self::AuthStore,
            TransportError::AuthBusy => Self::AuthBusy,
            TransportError::AuthData => Self::AuthData,
            TransportError::AuthStatus(status) => Self::AuthStatus(status),
            TransportError::Timeout => Self::Timeout,
            TransportError::Transport => Self::Transport,
            TransportError::HttpStatus(status) => Self::HttpStatus(status),
            TransportError::ResponseTooLarge => Self::ResponseTooLarge,
        }
    }
}

pub(super) fn private_path(path: &Path) -> Result<std::path::PathBuf, ThinkError> {
    let tmp = fs::canonicalize("tmp").map_err(|_| ThinkError::Recording)?;
    if tmp
        != std::env::current_dir()
            .map_err(|_| ThinkError::Recording)?
            .join("tmp")
    {
        return Err(ThinkError::Recording);
    }
    let parent = fs::canonicalize(path.parent().ok_or(ThinkError::Recording)?)
        .map_err(|_| ThinkError::Recording)?;
    if !parent.starts_with(&tmp)
        || parent.strip_prefix(&tmp).ok().is_none_or(|p| {
            p.components()
                .any(|component| component.as_os_str() == ".git")
        })
    {
        return Err(ThinkError::Recording);
    }
    Ok(parent.join(path.file_name().ok_or(ThinkError::Recording)?))
}

fn check_file(path: &Path) -> Result<(), ThinkError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.mode() & 0o077 != 0 || meta.nlink() != 1 {
                    return Err(ThinkError::Recording);
                }
            }
            if !meta.is_file() {
                return Err(ThinkError::Recording);
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(ThinkError::Recording),
    }
    Ok(())
}

impl Writer {
    pub(super) fn open(path: &Path) -> Result<Self, ThinkError> {
        check_file(path)?;
        let mut options = OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(path)
            .map(|file| Self(Mutex::new(file)))
            .map_err(|_| ThinkError::Recording)
    }

    pub(super) fn save(
        &self,
        request: Value,
        result: &Result<Vec<u8>, ThinkError>,
        usage: Option<ThinkUsage>,
    ) -> Result<(), ThinkError> {
        let response = match result {
            Ok(body) => Ok(STANDARD.encode(body)),
            Err(err) => Err(TransportError::try_from(err)?),
        };
        let entry = Entry {
            version: 1,
            request,
            response,
            usage,
        };
        let mut line = serde_json::to_vec(&entry).map_err(|_| ThinkError::Recording)?;
        line.push(b'\n');
        let mut file = self.0.lock().map_err(|_| ThinkError::Recording)?;
        file.lock().map_err(|_| ThinkError::Recording)?;
        let written = file.write_all(&line).and_then(|()| file.sync_data());
        let unlocked = file.unlock();
        written.and(unlocked).map_err(|_| ThinkError::Recording)
    }
}

impl Replay {
    pub(super) fn open(path: &Path) -> Result<Self, ThinkError> {
        check_file(path)?;
        let file = File::open(path).map_err(|_| ThinkError::Recording)?;
        file.lock_shared().map_err(|_| ThinkError::Recording)?;
        let mut entries: HashMap<_, VecDeque<_>> = HashMap::new();
        for line in BufReader::new(file).lines() {
            let line = line.map_err(|_| ThinkError::Recording)?;
            let entry: Entry = serde_json::from_str(&line).map_err(|_| ThinkError::Recording)?;
            if entry.version != 1 {
                return Err(ThinkError::Recording);
            }
            entries
                .entry(key(&entry.request))
                .or_default()
                .push_back(entry);
        }
        if entries.is_empty() {
            return Err(ThinkError::Recording);
        }
        Ok(Self {
            entries: Mutex::new(entries),
        })
    }

    pub(super) fn answer(&self, request: &Value) -> Result<Vec<u8>, ThinkError> {
        let mut entries = self.entries.lock().map_err(|_| ThinkError::Recording)?;
        let queue = entries
            .get_mut(&key(request))
            .ok_or(ThinkError::ReplayMiss)?;
        if queue.front().is_none_or(|entry| entry.request != *request) {
            return Err(ThinkError::ReplayMiss);
        }
        let entry = queue.pop_front().expect("verified queue head");
        let encoded = entry.response?;
        STANDARD.decode(encoded).map_err(|_| ThinkError::Recording)
    }
}

fn key(request: &Value) -> [u8; 32] {
    Sha256::digest(request.to_string()).into()
}
