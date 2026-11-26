//! App-owned storage; atomic replacement adapted from nefor's auth store.

use super::auth::Tokens;
use crate::ThinkError;

#[cfg(unix)]
pub(super) use unix::Store;

#[cfg(unix)]
mod unix {
    use super::{ThinkError, Tokens};
    use rustix::fs::{self as fd, Mode, OFlags};
    use std::{
        fs::{self, DirBuilder, File},
        io::{self, Read, Write},
        os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        path::{Path, PathBuf},
    };

    const MAX_FILE: u64 = 64 * 1024;
    const AUTH: &str = "chatgpt-auth.json";

    pub(in crate::chatgpt) struct Store(PathBuf);
    pub(in crate::chatgpt) struct Locked<'a> {
        store: &'a Store,
        _lock: File,
    }

    impl Store {
        pub(in crate::chatgpt) fn app() -> Result<Self, ThinkError> {
            let data = dirs::data_dir()
                .filter(|path| path.is_absolute())
                .ok_or(ThinkError::AuthStore)?;
            Ok(Self(data.join("cynosure")))
        }

        #[cfg(test)]
        pub(in crate::chatgpt) fn test_store(dir: &Path) -> Self {
            Self(dir.to_owned())
        }

        fn directory(&self, create: bool) -> Result<PathBuf, ThinkError> {
            let parent = self.0.parent().ok_or(ThinkError::AuthStore)?;
            // Resolve even if the data directory doesn't exist yet. Check its
            // nearest existing ancestor before creating anything in a checkout.
            let existing = parent
                .ancestors()
                .find(|path| path.exists())
                .ok_or(ThinkError::AuthStore)?;
            reject_checkout(&existing.canonicalize().map_err(io_error)?)?;
            if create {
                fs::create_dir_all(parent).map_err(io_error)?;
            }
            let parent = parent.canonicalize().map_err(|error| {
                if !create && error.kind() == io::ErrorKind::NotFound {
                    ThinkError::AuthRequired
                } else {
                    ThinkError::AuthStore
                }
            })?;
            reject_checkout(&parent)?;
            let dir = parent.join(self.0.file_name().ok_or(ThinkError::AuthStore)?);
            if create {
                match DirBuilder::new().mode(0o700).create(&dir) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(_) => return Err(ThinkError::AuthStore),
                }
            }
            let meta = fs::symlink_metadata(&dir).map_err(|error| {
                if !create && error.kind() == io::ErrorKind::NotFound {
                    ThinkError::AuthRequired
                } else {
                    ThinkError::AuthStore
                }
            })?;
            if !meta.is_dir() || !private(&meta) {
                return Err(ThinkError::AuthStore);
            }
            reject_checkout(&dir)?;
            Ok(dir)
        }

        pub(in crate::chatgpt) fn load(&self) -> Result<Tokens, ThinkError> {
            let file = open_file(&self.directory(false)?.join(AUTH), false)?;
            let mut bytes = Vec::new();
            file.take(MAX_FILE + 1)
                .read_to_end(&mut bytes)
                .map_err(io_error)?;
            if bytes.len() as u64 > MAX_FILE {
                return Err(ThinkError::AuthData);
            }
            let tokens: Tokens =
                serde_json::from_slice(&bytes).map_err(|_| ThinkError::AuthData)?;
            tokens.validate()?;
            Ok(tokens)
        }

        pub(in crate::chatgpt) fn lock(&self) -> Result<Locked<'_>, ThinkError> {
            let lock = open_file(&self.directory(true)?.join("chatgpt-auth.lock"), true)?;
            lock.try_lock().map_err(|error| match error {
                std::fs::TryLockError::WouldBlock => ThinkError::AuthBusy,
                std::fs::TryLockError::Error(_) => ThinkError::AuthStore,
            })?;
            Ok(Locked {
                store: self,
                _lock: lock,
            })
        }
    }

    impl Locked<'_> {
        pub(in crate::chatgpt) fn save(&self, tokens: &Tokens) -> Result<(), ThinkError> {
            tokens.validate()?;
            let bytes = serde_json::to_vec(tokens).map_err(|_| ThinkError::AuthData)?;
            if bytes.len() as u64 > MAX_FILE {
                return Err(ThinkError::AuthData);
            }
            let dir = self.store.directory(false)?;
            let path = dir.join(AUTH);
            match open_file(&path, false) {
                Ok(_) | Err(ThinkError::AuthRequired) => {}
                Err(error) => return Err(error),
            }
            let mut temp = tempfile::NamedTempFile::new_in(&dir).map_err(io_error)?;
            temp.as_file()
                .set_permissions(fs::Permissions::from_mode(0o600))
                .map_err(io_error)?;
            temp.write_all(&bytes).map_err(io_error)?;
            temp.as_file().sync_all().map_err(io_error)?;
            temp.persist(&path).map_err(|_| ThinkError::AuthStore)?;
            File::open(dir)
                .and_then(|file| file.sync_all())
                .map_err(io_error)
        }
    }

    fn private(meta: &fs::Metadata) -> bool {
        meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o077 == 0
    }

    fn open_file(path: &Path, lock: bool) -> Result<File, ThinkError> {
        let flags = OFlags::NOFOLLOW
            | OFlags::CLOEXEC
            | OFlags::NONBLOCK
            | if lock {
                OFlags::RDWR | OFlags::CREATE
            } else {
                OFlags::RDONLY
            };
        let file = File::from(
            fd::open(path, flags, Mode::RUSR | Mode::WUSR).map_err(|error| {
                if !lock && error == rustix::io::Errno::NOENT {
                    ThinkError::AuthRequired
                } else {
                    ThinkError::AuthStore
                }
            })?,
        );
        let meta = file.metadata().map_err(io_error)?;
        if !meta.is_file() || !private(&meta) || meta.nlink() != 1 {
            return Err(ThinkError::AuthStore);
        }
        Ok(file)
    }

    fn reject_checkout(dir: &Path) -> Result<(), ThinkError> {
        for ancestor in dir.ancestors() {
            match fs::symlink_metadata(ancestor.join(".git")) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                _ => return Err(ThinkError::AuthStore),
            }
        }
        Ok(())
    }

    fn io_error(_: io::Error) -> ThinkError {
        ThinkError::AuthStore
    }
}

#[cfg(not(unix))]
pub(super) struct Store;
#[cfg(not(unix))]
impl Store {
    pub(super) fn app() -> Result<Self, ThinkError> {
        Err(ThinkError::AuthStore)
    }
    pub(super) fn load(&self) -> Result<Tokens, ThinkError> {
        Err(ThinkError::AuthStore)
    }
    pub(super) fn lock(&self) -> Result<&Self, ThinkError> {
        Err(ThinkError::AuthStore)
    }
    pub(super) fn save(&self, _: &Tokens) -> Result<(), ThinkError> {
        Err(ThinkError::AuthStore)
    }
}
