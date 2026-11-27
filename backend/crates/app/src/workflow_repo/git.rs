use std::{
    collections::BTreeMap,
    io::{Read, Seek, Write},
    path::Path,
    process::{Command, Stdio},
};

use super::{CappedOutput, CommitId, Error, MAX_DOCUMENT, MAX_OUTPUT, Result, ZERO, hex, layout};

pub(super) struct History<'a> {
    pub root: &'a Path,
    pub executable: &'a Path,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Blob(pub(super) String);

type Tree = BTreeMap<String, Blob>;
const MAX_TREE: usize = 1024 * 1024;
const PATCH: &[&str] = &[
    "-p",
    "--no-renames",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--ignore-submodules=all",
];

impl History<'_> {
    pub fn head(&self) -> Result<Option<CommitId>> {
        layout::head(self.root)
    }

    pub fn resolve(&self, id: &CommitId, head: Option<&CommitId>) -> Result<()> {
        let head = head.ok_or(Error::Revision)?;
        if self
            .exact("cat-file", &["-t", id.as_str()], None, 16)
            .ok()
            .as_deref()
            != Some(b"commit\n")
        {
            return Err(Error::Revision);
        }
        self.exact(
            "merge-base",
            &["--is-ancestor", id.as_str(), head.as_str()],
            None,
            0,
        )
        .map(|_| ())
        .map_err(|_| Error::Revision)
    }

    pub fn tree(&self, commit: Option<&CommitId>) -> Result<Tree> {
        let mut tree = Tree::new();
        let Some(commit) = commit else {
            return Ok(tree);
        };
        let bytes = self.exact("ls-tree", &["-z", commit.as_str()], None, MAX_TREE)?;
        let text = utf8(bytes)?;
        for entry in text.split_terminator('\0') {
            let (header, name) = entry.split_once('\t').ok_or(Error::Layout)?;
            let oid = header.strip_prefix("100644 blob ").ok_or(Error::Layout)?;
            if !super::valid_tree_file(name)
                || !hex(oid, 40)
                || tree.insert(name.into(), Blob(oid.into())).is_some()
            {
                return Err(Error::Layout);
            }
        }
        Ok(tree)
    }

    fn parent(&self, id: &CommitId) -> Result<Option<CommitId>> {
        let text = self.text("rev-list", &["--parents", "-n", "1", id.as_str()], None, 82)?;
        let (found, parent) = text
            .split_once(' ')
            .map_or((text.as_str(), None), |(a, b)| (a, Some(b)));
        if found != id.as_str() {
            return Err(Error::Layout);
        }
        parent.map(str::parse).transpose()
    }

    pub fn require_change(
        &self,
        id: &CommitId,
        file: &str,
    ) -> Result<(Option<Blob>, Option<Blob>)> {
        let before = self.tree(self.parent(id)?.as_ref())?.remove(file);
        let after = self.tree(Some(id))?.remove(file);
        if before == after {
            return Err(Error::MissingWorkflow);
        }
        Ok((before, after))
    }

    pub fn blob(&self, expected: &Blob) -> Result<Vec<u8>> {
        let bytes = self.exact("cat-file", &["blob", &expected.0], None, MAX_DOCUMENT)?;
        // Verify the exact bytes, not a decoded or normalized JSON representation.
        if self.hash_blob(&bytes, false)? != *expected {
            return Err(Error::Layout);
        }
        Ok(bytes)
    }

    pub fn write_blob(&self, bytes: &[u8]) -> Result<Blob> {
        self.hash_blob(bytes, true)
    }

    fn hash_blob(&self, bytes: &[u8], write: bool) -> Result<Blob> {
        let args: &[&str] = if write {
            &["-w", "--stdin"]
        } else {
            &["--stdin"]
        };
        let oid = self.text("hash-object", args, Some(bytes), 41)?;
        if !hex(&oid, 40) {
            return Err(Error::Layout);
        }
        Ok(Blob(oid))
    }

    pub fn commit(
        &self,
        parent: Option<&CommitId>,
        tree: &Tree,
        message: &str,
    ) -> Result<CommitId> {
        let mut entries = Vec::new();
        for (name, blob) in tree {
            write!(entries, "100644 blob {}\t{}\0", blob.0, name)?;
        }
        if entries.len() > MAX_TREE {
            return Err(Error::Layout);
        }
        let tree = self.text("mktree", &["-z"], Some(&entries), 41)?;
        if !hex(&tree, 40) {
            return Err(Error::Layout);
        }
        let mut args = vec!["--no-gpg-sign", "-F", "-", &tree];
        if let Some(parent) = parent {
            args.extend(["-p", parent.as_str()]);
        }
        self.text("commit-tree", &args, Some(message.as_bytes()), 41)?
            .parse()
    }

    pub fn publish(&self, old: Option<&CommitId>, new: &CommitId) -> Result<()> {
        self.exact(
            "update-ref",
            &[
                "--no-deref",
                layout::BRANCH,
                new.as_str(),
                old.map_or(ZERO, CommitId::as_str),
            ],
            None,
            0,
        )?;
        Ok(())
    }

    pub fn last_change(&self, head: &CommitId, file: &str) -> Result<CommitId> {
        self.text(
            "log",
            &["-1", "--format=%H", head.as_str(), "--", file],
            None,
            41,
        )?
        .parse()
    }

    pub fn revisions(&self, head: &CommitId, file: &str) -> Result<Vec<CommitId>> {
        self.text(
            "log",
            &["-n", "100", "--format=%H", head.as_str(), "--", file],
            None,
            4100,
        )?
        .lines()
        .map(str::parse)
        .collect()
    }

    pub fn log(&self, head: &CommitId, file: &str) -> Result<CappedOutput> {
        self.visible(
            "log",
            &["-n", "100", "--format=%H%n%B", head.as_str(), "--", file],
        )
    }

    pub fn show(&self, commit: &CommitId, file: &str) -> Result<CappedOutput> {
        let mut args = vec!["--format=commit %H%n%B"];
        args.extend(PATCH);
        args.extend([commit.as_str(), "--", file]);
        self.visible("show", &args)
    }

    pub fn diff_change(&self, commit: &CommitId, file: &str) -> Result<CappedOutput> {
        let mut args = vec!["--root", "--no-commit-id"];
        args.extend(PATCH);
        args.extend([commit.as_str(), "--", file]);
        self.visible("diff-tree", &args)
    }

    pub fn diff(&self, from: &CommitId, to: &CommitId, file: &str) -> Result<CappedOutput> {
        let mut args = vec!["--no-commit-id"];
        args.extend(PATCH);
        args.extend([from.as_str(), to.as_str(), "--", file]);
        self.visible("diff-tree", &args)
    }

    fn text(
        &self,
        op: &'static str,
        args: &[&str],
        input: Option<&[u8]>,
        cap: usize,
    ) -> Result<String> {
        let mut text = utf8(self.exact(op, args, input, cap)?)?;
        if text.pop() != Some('\n') {
            return Err(Error::Layout);
        }
        Ok(text)
    }

    fn exact(
        &self,
        op: &'static str,
        args: &[&str],
        input: Option<&[u8]>,
        cap: usize,
    ) -> Result<Vec<u8>> {
        let (bytes, truncated) = self.run(op, args, input, cap)?;
        if truncated {
            return Err(Error::Git(op));
        }
        Ok(bytes)
    }

    fn visible(&self, op: &'static str, args: &[&str]) -> Result<CappedOutput> {
        let (mut bytes, truncated) = self.run(op, args, None, MAX_OUTPUT)?;
        if let Err(error) = std::str::from_utf8(&bytes)
            && truncated
            && error.error_len().is_none()
        {
            bytes.truncate(error.valid_up_to());
        }
        Ok(CappedOutput {
            text: utf8(bytes)?,
            truncated,
        })
    }

    // The only process entry point is private to these fixed operations. It
    // sees no inherited Git variables, config, pagers, helpers or credentials.
    fn run(
        &self,
        op: &'static str,
        args: &[&str],
        input: Option<&[u8]>,
        cap: usize,
    ) -> Result<(Vec<u8>, bool)> {
        let stdin = if let Some(input) = input {
            let mut file = tempfile::tempfile_in(self.root)?;
            file.write_all(input)?;
            file.rewind()?;
            Stdio::from(file)
        } else {
            Stdio::null()
        };
        let mut child = Command::new(self.executable)
            .env_clear()
            .envs([
                ("LC_ALL", "C"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_ATTR_NOSYSTEM", "1"),
                ("GIT_NO_LAZY_FETCH", "1"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_ALLOW_PROTOCOL", ""),
                ("GIT_AUTHOR_NAME", "Cynosure"),
                ("GIT_COMMITTER_NAME", "Cynosure"),
                ("GIT_AUTHOR_EMAIL", "cynosure@local.invalid"),
                ("GIT_COMMITTER_EMAIL", "cynosure@local.invalid"),
            ])
            .current_dir(self.root)
            .args([
                "--no-pager",
                "--no-replace-objects",
                "--literal-pathspecs",
                "--git-dir=history.git",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.attributesFile=/dev/null",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
                "-c",
                "core.fsync=loose-object,reference",
            ])
            .arg(op)
            .args(args)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut bytes = Vec::new();
        let read = child
            .stdout
            .take()
            .expect("piped stdout")
            .take(cap as u64 + 1)
            .read_to_end(&mut bytes);
        let truncated = bytes.len() > cap;
        if read.is_err() || truncated {
            let _ = child.kill();
        }
        let status = child.wait()?;
        read?;
        if !status.success() && !truncated {
            return Err(Error::Git(op));
        }
        bytes.truncate(cap);
        Ok((bytes, truncated))
    }
}

pub(super) fn utf8(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|_| Error::Layout)
}
