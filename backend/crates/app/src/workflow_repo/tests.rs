use std::{
    os::unix::fs::{PermissionsExt, symlink},
    sync::{Arc, Barrier},
};

use cynosure_contract::{channel::RunId, types::Bindings};
use cynosure_flow_executor::{Start, Status};
use serde_json::json;

use super::*;
use crate::{DemoClock, NoModel, UserHost, UserStorage};

const FLOW: &str = r#"{
    "trigger": {"kind":"manual"}, "entry":"wait",
    "nodes": {"wait":{"kind":"timer","delay":{"amount":1,"unit":"seconds"}},
              "finish":{"kind":"timer","delay":{"amount":2,"unit":"seconds"}}},
    "control_edges": {"next":{"from":"wait","to":"finish","route":"next"}}, "data_edges": []
}"#;

fn fixture() -> (tempfile::TempDir, WorkflowRepo) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tmp");
    fs::create_dir_all(&path).unwrap();
    let temp = tempfile::tempdir_in(path.canonicalize().unwrap()).unwrap();
    let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("git"))
        .find(|p| p.is_absolute() && p.is_file())
        .expect("git installed");
    let storage =
        UserStorage::new(temp.path().join("user.sqlite"), Arc::new(DemoClock::System)).unwrap();
    let repo = storage.open_workflow_repo(&git).unwrap();
    assert_eq!(repo.root, temp.path().join("user.sqlite.workflows"));
    (temp, repo)
}

fn request(name: &str, document: &str, old: Option<&str>) -> WriteRequest {
    WriteRequest {
        name: name.parse().unwrap(),
        new_string: document.into(),
        old_string: old.map(Into::into),
    }
}

fn chat() -> ChatChange {
    ChatChange::from_trusted_chat("chat:019", "Tune the synthetic timer").unwrap()
}

fn write(repo: &WorkflowRepo, name: &str, document: &str) -> CommitId {
    let WriteOutcome::Checked { commit, .. } = repo
        .write(request(name, document, None), &chat(), &Registry::default())
        .unwrap()
    else {
        panic!("expected valid workflow")
    };
    commit
}

fn output(repo: &WorkflowRepo, command: GitCommand) -> CappedOutput {
    let GitOutcome::Output { output } = repo.git(command, None, &Registry::default()).unwrap()
    else {
        panic!("expected history output")
    };
    output
}

#[test]
fn invalid_drafts_stay_editable_and_only_checked_named_bytes_enter_history() {
    let (_tmp, repo) = fixture();
    let name: WorkflowName = "timer".parse().unwrap();
    let registry = Registry::default();
    let first = write(&repo, "timer", FLOW);
    let other = write(&repo, "other", FLOW);
    let WriteOutcome::Invalid { diagnostic } = repo
        .write(request("other", "{", None), &chat(), &registry)
        .unwrap()
    else {
        panic!("expected diagnostic")
    };
    assert_eq!(
        diagnostic.code,
        cynosure_flow_executor::checker::Code::Schema
    );
    assert_eq!(
        fs::read(repo.draft(&"other".parse().unwrap())).unwrap(),
        b"{"
    );
    let invalid = repo.write(
        request("timer", "missing", Some("wait")),
        &chat(),
        &registry,
    );
    assert!(matches!(invalid, Err(Error::FragmentExpectedOnce)));
    assert_eq!(fs::read(repo.draft(&name)).unwrap(), FLOW.as_bytes());
    let WriteOutcome::Invalid { .. } = repo
        .write(
            request(
                "timer",
                "\"delay\":{}",
                Some("\"delay\":{\"amount\":1,\"unit\":\"seconds\"}"),
            ),
            &chat(),
            &registry,
        )
        .unwrap()
    else {
        panic!("expected invalid edit")
    };
    assert_eq!(repo.history().head().unwrap(), Some(other.clone()));
    let WriteOutcome::Checked {
        commit,
        created: true,
        diff,
        ..
    } = repo
        .write(
            request(
                "timer",
                "\"delay\":{\"amount\":4,\"unit\":\"seconds\"}",
                Some("\"delay\":{}"),
            ),
            &chat(),
            &registry,
        )
        .unwrap()
    else {
        panic!("expected repaired draft")
    };
    assert!(diff.text.contains("amount\":4"));
    assert_eq!(
        repo.load_version(&name, &first, &registry)
            .unwrap()
            .document(),
        FLOW.as_bytes()
    );
    assert_eq!(
        repo.load_version(&name, &commit, &registry)
            .unwrap()
            .document(),
        FLOW.replace("amount\":1", "amount\":4").as_bytes()
    );
    assert_eq!(
        repo.load_version(&"other".parse().unwrap(), &commit, &registry)
            .unwrap()
            .document(),
        FLOW.as_bytes()
    );
    let log = output(&repo, GitCommand::Log { name: name.clone() }).text;
    assert!(log.contains(&first.0) && log.contains(&commit.0) && !log.contains(&other.0));
    assert!(log.contains("Tune the synthetic timer\n\nChat-Message: chat:019"));
    assert!(matches!(
        repo.git(
            GitCommand::Show {
                name,
                commit: other
            },
            None,
            &registry
        ),
        Err(Error::MissingWorkflow)
    ));
    assert!(matches!(
        replace_once("aaa", "aa", "x"),
        Err(Error::FragmentExpectedOnce)
    ));
    assert!(matches!(
        replace_once("a", "", "x"),
        Err(Error::FragmentExpectedOnce)
    ));
}

#[test]
fn grammar_revision_and_private_layout_fail_closed() {
    let (tmp, repo) = fixture();
    for name in [
        "../outside",
        "/outside",
        "--all",
        ".git",
        "a/b",
        "A",
        "a.json",
        ":(glob)*",
    ] {
        assert!(name.parse::<WorkflowName>().is_err(), "{name}");
    }
    for cmd in [
        json!({"command":"push","name":"timer"}),
        json!({"command":"config","name":"timer"}),
        json!({"command":"log","name":"timer","args":["--all"]}),
        json!({"command":"show","name":"timer","commit":"HEAD~1"}),
    ] {
        assert!(serde_json::from_value::<GitCommand>(cmd).is_err());
    }
    let other = WorkflowRepo::open(&tmp.path().join("other-user"), &repo.executable).unwrap();
    let first = write(&repo, "timer", FLOW);
    write(&other, "timer", &FLOW.replace("amount\":1", "amount\":7"));
    let name = "timer".parse().unwrap();
    let registry = Registry::default();
    assert!(matches!(
        other.load_version(&name, &first, &registry),
        Err(Error::Revision)
    ));
    assert!(matches!(
        repo.load_version(
            &name,
            &repo
                .history()
                .write_blob(b"loose blob")
                .unwrap()
                .0
                .parse()
                .unwrap(),
            &registry
        ),
        Err(Error::Revision)
    ));
    let orphan = repo
        .history()
        .commit(
            None,
            &repo.history().tree(Some(&first)).unwrap(),
            "Unpublished\n",
        )
        .unwrap();
    assert!(matches!(
        repo.load_version(&name, &orphan, &registry),
        Err(Error::Revision)
    ));
    assert_eq!(
        fs::metadata(&repo.root).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let outside = tmp.path().join("outside");
    fs::write(&outside, "do not change").unwrap();
    let draft = repo.draft(&name);
    fs::remove_file(&draft).unwrap();
    symlink(&outside, &draft).unwrap();
    assert!(matches!(
        repo.write(request("timer", FLOW, None), &chat(), &registry),
        Err(Error::Layout)
    ));
    assert_eq!(fs::read_to_string(&outside).unwrap(), "do not change");
    fs::remove_file(&draft).unwrap();
    fs::hard_link(&outside, &draft).unwrap();
    assert!(matches!(
        repo.load_version(&name, &first, &registry),
        Err(Error::Layout)
    ));
    fs::remove_file(&draft).unwrap();
    let alias = tmp.path().join("alias");
    symlink(&repo.root, &alias).unwrap();
    assert!(matches!(
        WorkflowRepo::open(&alias, &repo.executable),
        Err(Error::Layout)
    ));
    let config = repo.root.join("history.git/config");
    let original = fs::read(&config).unwrap();
    fs::write(&config, "[include]\npath = /dev/null\n").unwrap();
    assert!(matches!(
        repo.load_version(&name, &first, &registry),
        Err(Error::Layout)
    ));
    fs::write(&config, original).unwrap();
    fs::create_dir(repo.root.join("history.git/objects/info")).unwrap();
    assert!(matches!(
        repo.load_version(&name, &first, &registry),
        Err(Error::Layout)
    ));
}

#[test]
fn ignores_inherited_git_environment() {
    let (tmp, _repo) = fixture();
    let absent = tmp.path().join("must-not-be-created");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "workflow_repo::tests::invalid_drafts_stay_editable_and_only_checked_named_bytes_enter_history"])
        .env("GIT_DIR", &absent)
        .env("GIT_INDEX_FILE", &absent)
        .env("GIT_OBJECT_DIRECTORY", &absent)
        .env("GIT_CONFIG_COUNT", "not-a-number")
        .output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}"
    );
    assert!(!absent.exists());
}

#[test]
fn immutable_load_and_revert_recheck_admission() {
    let (_tmp, repo) = fixture();
    let name: WorkflowName = "timer".parse().unwrap();
    let history = repo.history();
    // Simulate an old admitted revision that the current checker rejects.
    let invalid_blob = history.write_blob(b"{}").unwrap();
    let old = history
        .commit(None, &[(name.file(), invalid_blob)].into(), "Old policy\n")
        .unwrap();
    history.publish(None, &old).unwrap();
    let current = write(&repo, "timer", FLOW);
    let registry = Registry::default();
    assert!(matches!(
        repo.load_version(&name, &old, &registry),
        Err(Error::InvalidVersion(_))
    ));
    assert!(matches!(
        repo.git(
            GitCommand::Revert {
                name: name.clone(),
                commit: current.clone()
            },
            Some(&chat()),
            &registry
        ),
        Err(Error::InvalidVersion(_))
    ));
    assert_eq!(history.head().unwrap(), Some(current));
    assert_eq!(fs::read(repo.draft(&name)).unwrap(), FLOW.as_bytes());
}

#[test]
fn capped_history_and_serialized_independent_handles() {
    let (_tmp, repo) = fixture();
    let large = format!("{FLOW}\n{}\n", " ".repeat(MAX_OUTPUT * 2));
    let first = write(&repo, "timer", &large);
    let capped = output(
        &repo,
        GitCommand::Show {
            name: "timer".parse().unwrap(),
            commit: first,
        },
    );
    assert!(capped.truncated && capped.text.len() <= MAX_OUTPUT);
    let barrier = Barrier::new(2);
    std::thread::scope(|scope| {
        for (old, new) in [("amount\":1", "amount\":4"), ("amount\":2", "amount\":6")] {
            let repo = WorkflowRepo::open(&repo.root, &repo.executable).unwrap();
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                assert!(matches!(
                    repo.write(
                        request("timer", new, Some(old)),
                        &chat(),
                        &Registry::default()
                    )
                    .unwrap(),
                    WriteOutcome::Checked { created: true, .. }
                ));
            });
        }
    });
    let name = "timer".parse().unwrap();
    let version = repo
        .load_version(
            &name,
            &repo.history().head().unwrap().unwrap(),
            &Registry::default(),
        )
        .unwrap();
    assert_eq!(
        version.document(),
        large
            .replace("amount\":1", "amount\":4")
            .replace("amount\":2", "amount\":6")
            .as_bytes()
    );
}

#[tokio::test]
async fn resume_uses_pinned_graph_and_rollback_cannot_start_a_run() {
    let (tmp, repo) = fixture();
    let name = "timer".parse().unwrap();
    let registry = Registry::default();
    let storage =
        UserStorage::new(tmp.path().join("user.sqlite"), Arc::new(DemoClock::System)).unwrap();
    let first = write(&repo, "timer", FLOW);
    let snap = repo.load_version(&name, &first, &registry).unwrap();
    let pinned = snap.commit().clone();
    let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(())).unwrap();
    let run = RunId("pinned-test".into());
    host.start(
        run.clone(),
        snap.into_flow(),
        Start::Manual(Bindings::new()),
    )
    .await
    .unwrap();
    assert_eq!(
        host.executor.poll(&run, 0).await.unwrap().status,
        Status::AwaitingTimer { deadline_ms: 1000 }
    );
    let edited = write(&repo, "timer", &FLOW.replace("amount\":2", "amount\":9"));
    write(&repo, "unrelated", FLOW);
    let output = output(
        &repo,
        GitCommand::Diff {
            name: name.clone(),
            from: first.clone(),
            to: edited.clone(),
        },
    );
    assert!(output.text.contains("amount\":9"));
    repo.write(request("timer", "not JSON", None), &chat(), &registry)
        .unwrap();
    let revert = || {
        repo.git(
            GitCommand::Revert {
                name: name.clone(),
                commit: edited.clone(),
            },
            Some(&chat()),
            &registry,
        )
    };
    assert!(matches!(revert(), Err(Error::RevertConflict)));
    assert!(matches!(
        repo.git(
            GitCommand::RestoreFile { name: name.clone() },
            None,
            &registry
        )
        .unwrap(),
        GitOutcome::Restored { .. }
    ));
    assert!(matches!(
        repo.git(
            GitCommand::Revert {
                name: name.clone(),
                commit: edited.clone()
            },
            None,
            &registry
        ),
        Err(Error::Provenance)
    ));
    // Reopen the executor while HEAD still has the edited generation. The
    // second wait was not yet entered when the original run was checkpointed.
    drop(host);
    let host = UserHost::open(&storage, Arc::new(NoModel), |_| Ok(())).unwrap();
    assert_eq!(
        host.executor.poll(&run, 1000).await.unwrap().status,
        Status::Ready {
            node: "finish".into()
        }
    );
    assert_eq!(
        host.executor.poll(&run, 1000).await.unwrap().status,
        Status::AwaitingTimer { deadline_ms: 3000 }
    );
    assert!(matches!(
        host.executor.poll(&run, 3000).await.unwrap().status,
        Status::Completed { .. }
    ));
    let GitOutcome::Reverted {
        commit,
        exists: true,
        ..
    } = revert().unwrap()
    else {
        panic!("reverted bytes must exist")
    };
    assert_eq!(
        repo.load_version(&name, &commit, &registry)
            .unwrap()
            .document(),
        FLOW.as_bytes()
    );
    assert_eq!(pinned, first);
    let GitOutcome::Reverted { exists: false, .. } = repo
        .git(
            GitCommand::Revert {
                name: name.clone(),
                commit: first,
            },
            Some(&chat()),
            &registry,
        )
        .unwrap()
    else {
        panic!("initial addition should be undone")
    };
    assert!(!repo.draft(&name).exists());
    assert_eq!(host.executor.runs().await.unwrap(), vec![run]);
}

#[test]
fn profile_history_is_bounded_isolated_and_never_a_workflow() {
    use super::preferences::{Edit, EditError, Section};
    let (tmp, repo) = fixture();
    let save = |section, expected, text: String| {
        repo.change_preference(section, expected, Edit::Save { text }, "Profile edit")
    };
    let instructions = "я".repeat(1500);
    assert!(matches!(
        save(Section::Instructions, None, format!("{instructions}я")),
        Err(EditError::Invalid)
    ));
    let first = save(Section::Instructions, None, instructions.clone())
        .unwrap()
        .unwrap();
    assert!(matches!(
        save(Section::Instructions, None, "stale".into()),
        Err(EditError::Stale)
    ));
    assert!(matches!(
        save(Section::Rules, None, "Списками\nсписками!".into()),
        Err(EditError::Invalid)
    ));
    assert!(matches!(
        save(Section::Rules, None, "я".repeat(1001)),
        Err(EditError::Invalid)
    ));
    let rule = save(Section::Rules, None, "Отвечать списками".into())
        .unwrap()
        .unwrap();
    let second = save(Section::Instructions, Some(&first), "Пиши подробно".into())
        .unwrap()
        .unwrap();
    assert!(matches!(
        repo.change_preference(
            Section::Instructions,
            Some(&second),
            Edit::Restore { commit: rule },
            "Wrong file"
        ),
        Err(EditError::Invalid)
    ));
    let restored = repo
        .change_preference(
            Section::Instructions,
            Some(&second),
            Edit::Restore {
                commit: first.clone(),
            },
            "Restore instructions",
        )
        .unwrap()
        .unwrap();
    let prefs = repo.preferences(true).unwrap();
    assert_eq!(prefs.instructions.text, instructions);
    assert_eq!(
        prefs.instructions.history,
        vec![restored.clone(), second, first]
    );
    assert_eq!(prefs.rules.text, "Отвечать списками");
    assert!(
        repo.load_document(&"user-instructions".parse().unwrap(), &restored)
            .is_err()
    );
    let another = WorkflowRepo::open(&tmp.path().join("another"), &repo.executable).unwrap();
    assert!(
        another
            .preferences(true)
            .unwrap()
            .instructions
            .text
            .is_empty()
    );
}
