use std::process::Command;

fn app() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_cynosure-app"));
    // Help and argument validation must not initialize a provider.
    command.env("CYNOSURE_LLM_PROVIDER", "invalid-provider");
    command
}

#[test]
fn help_lists_login_and_login_help_exits_without_signing_in() {
    for args in [&["--help"][..], &["chatgpt-login", "--help"]] {
        let output = app().args(args).output().unwrap();
        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert!(
            String::from_utf8(output.stdout)
                .unwrap()
                .contains("cynosure-app chatgpt-login [--help]")
        );
    }
}

#[test]
fn login_rejects_extra_arguments() {
    for args in [
        &["chatgpt-login", "--port", "0"][..],
        &["chatgpt-login", "--help", "extra"],
    ] {
        let output = app().args(args).output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("Usage: cynosure-app chatgpt-login [--help]")
        );
    }
}

#[test]
fn invalid_provider_is_not_treated_as_offline() {
    let output = app().output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("CYNOSURE_LLM_PROVIDER")
    );
}

#[test]
fn evaluator_requires_explicit_chatgpt_opt_in_before_opening_archive() {
    let help = app()
        .args(["eval-email-triage", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success());
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("--live-chatgpt ARCHIVE")
    );
    for (provider, args, expected) in [
        (
            "chatgpt",
            vec!["eval-email-triage", "missing.zip"],
            "Usage:",
        ),
        (
            "openai",
            vec!["eval-email-triage", "--live-chatgpt", "missing.zip"],
            "requires CYNOSURE_LLM_PROVIDER=chatgpt",
        ),
    ] {
        let output = app()
            .env("CYNOSURE_LLM_PROVIDER", provider)
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8(output.stderr).unwrap().contains(expected));
    }
}
