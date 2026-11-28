//! Private workflow authoring history, with no execution or activation authority.
mod git;
mod layout;
pub(crate) mod preferences;
#[cfg(test)]
mod tests;

use cynosure_contract::flow::Flow;
use cynosure_flow_executor::checker::{CheckedFlow, Diagnostic, Registry, check_json};
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    str::FromStr,
};

const MAX_DOCUMENT: usize = 256 * 1024;
const MAX_OUTPUT: usize = 32 * 1024;
const ZERO: &str = "0000000000000000000000000000000000000000";

macro_rules! checked_string {
    ($type:ident, $error:ident, $valid:expr) => {
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $type(String);
        impl $type {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl FromStr for $type {
            type Err = Error;
            fn from_str(s: &str) -> Result<Self> {
                if ($valid)(s) {
                    Ok(Self(s.into()))
                } else {
                    Err(Error::$error)
                }
            }
        }
        impl TryFrom<String> for $type {
            type Error = Error;
            fn try_from(s: String) -> Result<Self> {
                s.parse()
            }
        }
        impl From<$type> for String {
            fn from(value: $type) -> Self {
                value.0
            }
        }
        impl fmt::Display for $type {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

fn hex(s: &str, width: usize) -> bool {
    s.len() == width
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

checked_string!(WorkflowName, Name, |s: &str| {
    !s.is_empty()
        && s.len() <= 64
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
});
checked_string!(CommitId, Revision, |s: &str| hex(s, 40) && s != ZERO);

impl WorkflowName {
    fn file(&self) -> String {
        format!("{}.json", self.0)
    }
    fn from_file(file: &str) -> Result<Self> {
        file.strip_suffix(".json").ok_or(Error::Layout)?.parse()
    }
}

#[derive(Debug)]
pub enum Error {
    Name,
    Revision,
    Layout,
    Provenance,
    MissingWorkflow,
    FragmentExpectedOnce,
    DocumentTooLarge,
    RevertConflict,
    InvalidVersion(Box<Diagnostic>),
    Git(&'static str),
    Io(io::Error),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name => f.write_str("invalid workflow name"),
            Self::Revision => f.write_str("expected a full canonical commit ID in this store's history"),
            Self::Layout => f.write_str("unexpected or insecure workflow store layout"),
            Self::Provenance => f.write_str("invalid or missing chat message ID or change intent"),
            Self::MissingWorkflow => f.write_str("workflow not found at the selected version"),
            Self::FragmentExpectedOnce => f.write_str("expected one nonempty literal fragment occurrence"),
            Self::DocumentTooLarge => f.write_str("workflow document exceeds 256 KiB"),
            Self::RevertConflict => f.write_str("the commit did not change this workflow, its change is no longer current, or its draft is dirty"),
            Self::InvalidVersion(d) => write!(f, "{}: {}", d.pointer, d.message),
            Self::Git(op) => write!(f, "workflow history operation failed: {op}"),
            Self::Io(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for Error {}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
pub type Result<T> = std::result::Result<T, Error>;

/// Construct in the host from the authenticated chat message ID, not tool input.
#[derive(Clone, Debug)]
pub struct ChatChange {
    message_id: String,
    intent: String,
}
impl ChatChange {
    pub fn from_trusted_chat(message_id: &str, intent: &str) -> Result<Self> {
        if message_id.is_empty()
            || message_id.len() > 256
            || !message_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'/'))
            || intent.trim().is_empty()
            || intent.len() > 1024
            || intent.chars().any(char::is_control)
        {
            return Err(Error::Provenance);
        }
        Ok(Self {
            message_id: message_id.into(),
            intent: intent.trim().into(),
        })
    }
    fn message(&self) -> String {
        format!("{}\n\nChat-Message: {}\n", self.intent, self.message_id)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WriteRequest {
    pub name: WorkflowName,
    pub new_string: String,
    #[serde(default)]
    pub old_string: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum GitCommand {
    Log {
        name: WorkflowName,
    },
    Show {
        name: WorkflowName,
        commit: CommitId,
    },
    Diff {
        name: WorkflowName,
        from: CommitId,
        to: CommitId,
    },
    Revert {
        name: WorkflowName,
        commit: CommitId,
    },
    /// Equivalent to `checkout -- <name>.json`: resets just the draft from HEAD.
    RestoreFile {
        name: WorkflowName,
    },
}

#[derive(Debug, Default, Serialize)]
pub struct CappedOutput {
    pub text: String,
    pub truncated: bool,
}
#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WriteOutcome {
    Invalid {
        diagnostic: Box<Diagnostic>,
    },
    Checked {
        commit: CommitId,
        created: bool,
        checked: Box<CheckedFlow>,
        diff: CappedOutput,
    },
}
#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GitOutcome {
    Output {
        output: CappedOutput,
    },
    Reverted {
        commit: CommitId,
        exists: bool,
        diff: CappedOutput,
    },
    Restored {
        commit: CommitId,
    },
}

/// The exact stored bytes and their independently rechecked graph.
#[derive(Debug)]
pub struct WorkflowVersion {
    name: WorkflowName,
    commit: CommitId,
    document: String,
    checked: CheckedFlow,
}
impl WorkflowVersion {
    pub fn name(&self) -> &WorkflowName {
        &self.name
    }
    pub fn commit(&self) -> &CommitId {
        &self.commit
    }
    pub fn document(&self) -> &[u8] {
        self.document.as_bytes()
    }
    pub fn checked(&self) -> &CheckedFlow {
        &self.checked
    }
    pub fn into_flow(self) -> Flow {
        self.checked.flow
    }
}

#[derive(Debug)]
pub struct WorkflowRepo {
    root: PathBuf,
    executable: PathBuf,
}
impl crate::UserStorage {
    /// Enable the assistant profile in the same trusted per-user repository.
    pub fn with_assistant_profile(mut self, trusted_git: &Path) -> Result<Self> {
        self.preference_repo = Some(std::sync::Arc::new(self.open_workflow_repo(trusted_git)?));
        Ok(self)
    }

    /// Use the already-resolved user's database path, never an agent-supplied path.
    pub fn open_workflow_repo(&self, trusted_git: &Path) -> Result<WorkflowRepo> {
        WorkflowRepo::open(&workflow_path(&self.path)?, trusted_git)
    }
}

fn workflow_path(db: &Path) -> Result<std::path::PathBuf> {
    let mut directory = db.file_name().ok_or(Error::Layout)?.to_os_string();
    directory.push(".workflows");
    Ok(db.with_file_name(directory))
}

/// A jury database and its Git history are copied together. Older snapshots
/// have no sidecar and are provisioned when they are first opened.
pub(crate) fn copy_if_present(
    source_db: &Path,
    destination_db: &Path,
) -> Result<Option<std::path::PathBuf>> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let source = workflow_path(source_db)?;
    match std::fs::symlink_metadata(&source) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
        Ok(_) => {}
    }
    let _lock = layout::read_transaction(&source)?;
    let dest = workflow_path(destination_db)?;
    let parent = dest.parent().ok_or(Error::Layout)?;
    let stage = tempfile::tempdir_in(parent)?;
    std::fs::set_permissions(stage.path(), std::fs::Permissions::from_mode(0o700))?;
    fn copy_children(from: &Path, to: &Path) -> Result<()> {
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            if entry.file_name() == "lock" {
                continue;
            }
            let target = to.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                std::fs::DirBuilder::new().mode(0o700).create(&target)?;
                copy_children(&entry.path(), &target)?;
            } else {
                std::fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }
    copy_children(&source, stage.path())?;
    std::fs::copy(source.join("lock"), stage.path().join("lock"))?;
    // Reserve the name first so a pre-existing sidecar is never replaced.
    std::fs::DirBuilder::new().mode(0o700).create(&dest)?;
    if let Err(err) = std::fs::rename(stage.path(), &dest) {
        let _ = std::fs::remove_dir(&dest);
        return Err(err.into());
    }
    Ok(Some(dest))
}

impl WorkflowRepo {
    /// Both paths are host-controlled. Provision a separate root beside each user's database.
    pub fn open(root: &Path, trusted_git: &Path) -> Result<Self> {
        if !trusted_git.is_absolute() {
            return Err(Error::Layout);
        }
        let executable = trusted_git.canonicalize()?;
        if !executable.is_file() {
            return Err(Error::Layout);
        }
        let root = layout::root(root)?;
        let _lock = layout::lock(&root)?;
        layout::initialize(&root)?;
        layout::check(&root)?;
        Ok(Self { root, executable })
    }

    /// Install the initial checked document under the same history lock as chat writes.
    pub(crate) fn seed(
        &self,
        name: &WorkflowName,
        document: &str,
        registry: &Registry,
    ) -> Result<CommitId> {
        let _lock = layout::transaction(&self.root)?;
        check_json(document, registry).map_err(|d| Error::InvalidVersion(Box::new(d)))?;
        let history = self.history();
        let head = history.head()?;
        let mut tree = history.tree(head.as_ref())?;
        let file = name.file();
        let blob = history.write_blob(document.as_bytes())?;
        if let Some(existing) = tree.get(&file) {
            if existing != &blob {
                return Err(Error::Revision);
            }
            return history.last_change(head.as_ref().ok_or(Error::Layout)?, &file);
        }
        if layout::read(&self.draft(name), MAX_DOCUMENT)?.is_none() {
            layout::atomic_write(&self.draft(name), document.as_bytes())?;
        }
        tree.insert(file, blob);
        let commit = history.commit(head.as_ref(), &tree, "Install predefined scenario")?;
        history.publish(head.as_ref(), &commit)?;
        Ok(commit)
    }

    pub fn write(
        &self,
        request: WriteRequest,
        change: &ChatChange,
        registry: &Registry,
    ) -> Result<WriteOutcome> {
        let _lock = layout::transaction(&self.root)?;
        let file = request.name.file();
        let path = self.draft(&request.name);
        let candidate = match request.old_string {
            None => request.new_string,
            Some(old) => {
                let draft =
                    layout::read(&path, MAX_DOCUMENT)?.ok_or(Error::FragmentExpectedOnce)?;
                replace_once(&git::utf8(draft)?, &old, &request.new_string)?
            }
        };
        if candidate.len() > MAX_DOCUMENT {
            return Err(Error::DocumentTooLarge);
        }
        layout::atomic_write(&path, candidate.as_bytes())?;
        let checked = match check_json(&candidate, registry) {
            Ok(checked) => Box::new(checked),
            Err(diagnostic) => {
                return Ok(WriteOutcome::Invalid {
                    diagnostic: Box::new(diagnostic),
                });
            }
        };
        let history = self.history();
        let head = history.head()?;
        let mut tree = history.tree(head.as_ref())?;
        let blob = history.write_blob(candidate.as_bytes())?;
        if tree.get(&file) == Some(&blob) {
            let commit = history.last_change(head.as_ref().ok_or(Error::Layout)?, &file)?;
            return Ok(WriteOutcome::Checked {
                commit,
                created: false,
                checked,
                diff: CappedOutput::default(),
            });
        }
        tree.insert(file.clone(), blob);
        let commit = history.commit(head.as_ref(), &tree, &change.message())?;
        let diff = history.diff_change(&commit, &file)?;
        history.publish(head.as_ref(), &commit)?;
        Ok(WriteOutcome::Checked {
            commit,
            created: true,
            checked,
            diff,
        })
    }

    pub fn load_version(
        &self,
        name: &WorkflowName,
        commit: &CommitId,
        registry: &Registry,
    ) -> Result<WorkflowVersion> {
        let document = self.load_document(name, commit)?;
        let checked =
            check_json(&document, registry).map_err(|d| Error::InvalidVersion(Box::new(d)))?;
        Ok(WorkflowVersion {
            name: name.clone(),
            commit: commit.clone(),
            document,
            checked,
        })
    }

    /// Read the exact committed UTF-8 document without checking it against a registry.
    pub(crate) fn load_document(&self, name: &WorkflowName, commit: &CommitId) -> Result<String> {
        let _lock = layout::transaction(&self.root)?;
        let history = self.history();
        // The publication ref proves membership only; it never selects the blob.
        history.resolve(commit, history.head()?.as_ref())?;
        let tree = history.tree(Some(commit))?;
        git::utf8(history.blob(tree.get(&name.file()).ok_or(Error::MissingWorkflow)?)?)
    }

    pub fn git(
        &self,
        command: GitCommand,
        change: Option<&ChatChange>,
        registry: &Registry,
    ) -> Result<GitOutcome> {
        let _lock = layout::transaction(&self.root)?;
        let history = self.history();
        let head = history.head()?;
        match command {
            GitCommand::Log { name } => {
                let output = match &head {
                    None => CappedOutput::default(),
                    Some(head) => history.log(head, &name.file())?,
                };
                Ok(GitOutcome::Output { output })
            }
            GitCommand::Show { name, commit } => {
                history.resolve(&commit, head.as_ref())?;
                history.require_change(&commit, &name.file())?;
                Ok(GitOutcome::Output {
                    output: history.show(&commit, &name.file())?,
                })
            }
            GitCommand::Diff { name, from, to } => {
                history.resolve(&from, head.as_ref())?;
                history.resolve(&to, head.as_ref())?;
                if !history.tree(Some(&from))?.contains_key(&name.file())
                    && !history.tree(Some(&to))?.contains_key(&name.file())
                {
                    return Err(Error::MissingWorkflow);
                }
                Ok(GitOutcome::Output {
                    output: history.diff(&from, &to, &name.file())?,
                })
            }
            GitCommand::RestoreFile { name } => {
                let head = head.ok_or(Error::MissingWorkflow)?;
                let tree = history.tree(Some(&head))?;
                let blob = tree.get(&name.file()).ok_or(Error::MissingWorkflow)?;
                layout::atomic_write(&self.draft(&name), &history.blob(blob)?)?;
                Ok(GitOutcome::Restored { commit: head })
            }
            GitCommand::Revert { name, commit } => {
                let change = change.ok_or(Error::Provenance)?;
                history.resolve(&commit, head.as_ref())?;
                let (before, after) = history.require_change(&commit, &name.file())?;
                let mut tree = history.tree(head.as_ref())?;
                if tree.get(&name.file()) != after.as_ref() {
                    return Err(Error::RevertConflict);
                }
                let path = self.draft(&name);
                let expected = after.as_ref().map(|oid| history.blob(oid)).transpose()?;
                if layout::read(&path, MAX_DOCUMENT)? != expected {
                    return Err(Error::RevertConflict);
                }
                let document = before.as_ref().map(|oid| history.blob(oid)).transpose()?;
                if let Some(document) = &document {
                    check_json(
                        std::str::from_utf8(document).map_err(|_| Error::Layout)?,
                        registry,
                    )
                    .map_err(|d| Error::InvalidVersion(Box::new(d)))?;
                }
                let file = name.file();
                match before {
                    Some(blob) => {
                        tree.insert(file.clone(), blob);
                    }
                    None => {
                        tree.remove(&file);
                    }
                }
                let reverted = history.commit(
                    head.as_ref(),
                    &tree,
                    &format!("{}\nReverts: {commit}\n", change.message()),
                )?;
                let diff = history.diff_change(&reverted, &file)?;
                match &document {
                    Some(bytes) => layout::atomic_write(&path, bytes)?,
                    None => fs::remove_file(&path)?,
                }
                history.publish(head.as_ref(), &reverted)?;
                Ok(GitOutcome::Reverted {
                    commit: reverted,
                    exists: document.is_some(),
                    diff,
                })
            }
        }
    }

    fn draft(&self, name: &WorkflowName) -> PathBuf {
        self.root.join("drafts").join(name.file())
    }
    fn history(&self) -> git::History<'_> {
        git::History {
            root: &self.root,
            executable: &self.executable,
        }
    }
}

fn replace_once(document: &str, old: &str, new: &str) -> Result<String> {
    let Some(start) = document.find(old).filter(|_| !old.is_empty()) else {
        return Err(Error::FragmentExpectedOnce);
    };
    let next = start
        + document[start..]
            .chars()
            .next()
            .expect("nonempty match")
            .len_utf8();
    if document[next..].contains(old) {
        return Err(Error::FragmentExpectedOnce);
    }
    if document.len() - old.len() + new.len() > MAX_DOCUMENT {
        return Err(Error::DocumentTooLarge);
    }
    let mut result = document.to_owned();
    result.replace_range(start..start + old.len(), new);
    Ok(result)
}

fn valid_tree_file(file: &str) -> bool {
    preferences::Section::ALL
        .into_iter()
        .any(|section| section.file() == file)
        || WorkflowName::from_file(file).is_ok()
}
