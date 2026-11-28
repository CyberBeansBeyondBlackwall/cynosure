//! Two fixed, non-executable files in the user's existing workflow history.
use super::{
    CommitId, Error, WorkflowRepo,
    git::{History, utf8},
    layout,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Section {
    Instructions,
    Rules,
}

impl Section {
    pub(super) const ALL: [Self; 2] = [Self::Instructions, Self::Rules];
    pub(super) fn file(self) -> &'static str {
        match self {
            Self::Instructions => "user-instructions.txt",
            Self::Rules => "learned-rules.txt",
        }
    }
    fn validate(self, text: &str) -> bool {
        let cap = match self {
            Self::Instructions => 1500,
            Self::Rules => 1000,
        };
        if text.chars().count() > cap
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        {
            return false;
        }
        if self == Self::Rules && !text.is_empty() {
            let mut seen = HashSet::new();
            return text.split('\n').all(|line| {
                !line.is_empty()
                    && line == line.trim()
                    && !rule_key(line).is_empty()
                    && seen.insert(rule_key(line))
            });
        }
        true
    }
}

pub(crate) fn rule_key(rule: &str) -> String {
    rule.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[derive(Debug, Serialize)]
pub(crate) struct Document {
    pub text: String,
    pub revision: Option<CommitId>,
    pub history: Vec<CommitId>,
    pub history_text: BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct Preferences {
    pub instructions: Document,
    pub rules: Document,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum Edit {
    Save { text: String },
    Restore { commit: CommitId },
}

#[derive(Debug)]
pub(crate) enum EditError {
    Invalid,
    Stale,
    Store(Error),
}
impl From<Error> for EditError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

impl WorkflowRepo {
    pub(crate) fn preferences(&self, include_history: bool) -> super::Result<Preferences> {
        let _lock = layout::transaction(&self.root)?;
        let history = self.history();
        let head = history.head()?;
        Ok(Preferences {
            instructions: read(
                &history,
                head.as_ref(),
                Section::Instructions,
                include_history,
            )?,
            rules: read(&history, head.as_ref(), Section::Rules, include_history)?,
        })
    }

    pub(crate) fn change_preference(
        &self,
        section: Section,
        expected: Option<&CommitId>,
        edit: Edit,
        message: &str,
    ) -> Result<Option<CommitId>, EditError> {
        let _lock = layout::transaction(&self.root)?;
        let history = self.history();
        let head = history.head()?;
        let current = read(&history, head.as_ref(), section, false)?;
        if current.revision.as_ref() != expected {
            return Err(EditError::Stale);
        }
        let file = section.file();
        let (text, restored) = match edit {
            Edit::Save { text } => (text.replace("\r\n", "\n"), None),
            Edit::Restore { commit } => {
                history
                    .resolve(&commit, head.as_ref())
                    .map_err(|_| EditError::Invalid)?;
                let (_, after) =
                    history
                        .require_change(&commit, file)
                        .map_err(|error| match error {
                            Error::MissingWorkflow => EditError::Invalid,
                            error => error.into(),
                        })?;
                (
                    utf8(history.blob(&after.ok_or(EditError::Invalid)?)?)?,
                    Some(commit),
                )
            }
        };
        if !section.validate(&text) {
            return Err(EditError::Invalid);
        }
        if current.revision.is_some() && current.text == text {
            return Ok(None);
        }
        let mut tree = history.tree(head.as_ref())?;
        tree.insert(file.into(), history.write_blob(text.as_bytes())?);
        let message = match restored {
            Some(commit) => format!("{message}\n\nRestored-From: {}\n", commit.as_str()),
            None => message.to_owned(),
        };
        let commit = history.commit(head.as_ref(), &tree, &message)?;
        history.publish(head.as_ref(), &commit)?;
        Ok(Some(commit))
    }
}

fn read(
    history: &History<'_>,
    head: Option<&CommitId>,
    section: Section,
    include_history: bool,
) -> super::Result<Document> {
    let file = section.file();
    let Some(blob) = history.tree(head)?.remove(file) else {
        return Ok(Document {
            text: String::new(),
            revision: None,
            history: vec![],
            history_text: BTreeMap::new(),
        });
    };
    let text = utf8(history.blob(&blob)?)?;
    if !section.validate(&text) {
        return Err(Error::Layout);
    }
    let head = head.ok_or(Error::Layout)?;
    let revision = Some(history.last_change(head, file)?);
    let versions = if include_history {
        history.revisions(head, file)?
    } else {
        vec![]
    };
    let history_text = versions
        .iter()
        .map(|commit| {
            let blob = history
                .tree(Some(commit))?
                .remove(file)
                .ok_or(Error::Layout)?;
            Ok((commit.as_str().to_owned(), utf8(history.blob(&blob)?)?))
        })
        .collect::<super::Result<_>>()?;
    Ok(Document {
        text,
        revision,
        history: versions,
        history_text,
    })
}
