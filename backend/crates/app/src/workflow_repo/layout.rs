use std::{
    fs::{self, DirBuilder, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::Path,
};

use super::{CommitId, Error, Result, WorkflowName, hex};

pub(super) const BRANCH: &str = "refs/heads/workflows";
const HEAD: &[u8] = b"ref: refs/heads/workflows\n";
const CONFIG: &[u8] =
    b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n\tlogallrefupdates = false\n";

pub(super) fn root(path: &Path) -> Result<std::path::PathBuf> {
    let parent = path.parent().ok_or(Error::Layout)?;
    let name = path.file_name().ok_or(Error::Layout)?;
    if !path.is_absolute() || parent.canonicalize()?.as_os_str() != parent.as_os_str() {
        return Err(Error::Layout);
    }
    let path = parent.join(name);
    match private_dir(&path) {
        Ok(()) => (),
        Err(Error::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            match dir(&path) {
                Ok(()) => (),
                Err(Error::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists => (),
                Err(e) => return Err(e),
            }
            private_dir(&path)?;
        }
        Err(e) => return Err(e),
    }
    Ok(path)
}

pub(super) fn lock(root: &Path) -> Result<File> {
    private_dir(root)?;
    let path = root.join("lock");
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            regular(&fs::symlink_metadata(&path)?)?;
            OpenOptions::new().read(true).write(true).open(path)?
        }
        Err(e) => return Err(e.into()),
    };
    file.lock()?;
    Ok(file)
}

pub(super) fn transaction(root: &Path) -> Result<File> {
    let guard = lock(root)?;
    check(root)?;
    Ok(guard)
}

pub(super) fn read_transaction(root: &Path) -> Result<File> {
    private_dir(root)?;
    let path = root.join("lock");
    regular(&fs::symlink_metadata(&path)?)?;
    let guard = File::open(path)?;
    guard.lock_shared()?;
    check(root)?;
    Ok(guard)
}

pub(super) fn initialize(root: &Path) -> Result<()> {
    entries(root, |name, _| {
        known(name, &["lock", "history.git", "drafts"])
    })?;
    // No git init/templates, and never adopt a normal repository. A partially
    // initialized layout (e.g. interrupted provisioning) fails closed.
    if fs::read_dir(root)?.count() == 1 {
        let history = root.join("history.git");
        for folder in [
            root.join("drafts"),
            history.clone(),
            history.join("objects"),
            history.join("refs"),
            history.join("refs/heads"),
        ] {
            dir(&folder)?;
        }
        atomic_write(&history.join("config"), CONFIG)?;
        atomic_write(&history.join("HEAD"), HEAD)?;
    }
    Ok(())
}

// The service account owns this private directory. Filesystem edits by code
// running as that OS account are outside the request boundary; callers get
// neither the path nor permission to modify any repository metadata.
pub(super) fn check(root: &Path) -> Result<()> {
    entries(root, |name, _| {
        known(name, &["lock", "history.git", "drafts"])
    })?;
    let drafts = root.join("drafts");
    private_dir(&drafts)?;
    entries(&drafts, |name, path| {
        WorkflowName::from_file(name).map_err(|_| Error::Layout)?;
        regular(&fs::symlink_metadata(path)?)
    })?;
    let git = root.join("history.git");
    private_dir(&git)?;
    entries(&git, |name, _| {
        known(name, &["HEAD", "config", "objects", "refs"])
    })?;
    for (name, expected) in [("HEAD", HEAD), ("config", CONFIG)] {
        if read(&git.join(name), expected.len())?.as_deref() != Some(expected) {
            return Err(Error::Layout);
        }
    }
    let refs = git.join("refs");
    private_dir(&refs)?;
    entries(&refs, |name, _| known(name, &["heads"]))?;
    let heads = refs.join("heads");
    private_dir(&heads)?;
    entries(&heads, |name, _| known(name, &["workflows"]))?;
    head(root)?;
    let objects = git.join("objects");
    private_dir(&objects)?;
    entries(&objects, |name, folder| {
        // An allowlist for loose object paths excludes packs, alternates,
        // symlinked fanout dirs and all configuration-like metadata.
        if !hex(name, 2) || !secure_dir(&fs::symlink_metadata(folder)?) {
            return Err(Error::Layout);
        }
        entries(folder, |name, path| {
            if !hex(name, 38) {
                return Err(Error::Layout);
            }
            regular(&fs::symlink_metadata(path)?)
        })
    })
}

pub(super) fn head(root: &Path) -> Result<Option<CommitId>> {
    read(&root.join("history.git").join(BRANCH), 41)?
        .map(|bytes| {
            std::str::from_utf8(&bytes)
                .ok()
                .and_then(|s| s.strip_suffix('\n'))
                .and_then(|s| s.parse().ok())
                .ok_or(Error::Layout)
        })
        .transpose()
}

fn entries(path: &Path, mut check: impl FnMut(&str, &Path) -> Result<()>) -> Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        check(
            entry.file_name().to_str().ok_or(Error::Layout)?,
            &entry.path(),
        )?;
    }
    Ok(())
}

fn known(name: &str, allowed: &[&str]) -> Result<()> {
    if allowed.contains(&name) {
        Ok(())
    } else {
        Err(Error::Layout)
    }
}

fn dir(path: &Path) -> Result<()> {
    Ok(DirBuilder::new().mode(0o700).create(path)?)
}

fn secure_dir(m: &Metadata) -> bool {
    m.is_dir() && m.mode() & 0o022 == 0
}

fn private_dir(path: &Path) -> Result<()> {
    let m = fs::symlink_metadata(path)?;
    if secure_dir(&m) && m.mode() & 0o077 == 0 {
        Ok(())
    } else {
        Err(Error::Layout)
    }
}

fn regular(m: &Metadata) -> Result<()> {
    if m.is_file() && m.nlink() == 1 && m.mode() & 0o022 == 0 {
        Ok(())
    } else {
        Err(Error::Layout)
    }
}

pub(super) fn read(path: &Path, cap: usize) -> Result<Option<Vec<u8>>> {
    let m = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    regular(&m)?;
    let mut bytes = Vec::new();
    File::open(path)?
        .take(cap as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > cap {
        return Err(Error::Layout);
    }
    Ok(Some(bytes))
}

pub(super) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or(Error::Layout)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}
