// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Parsing and rendering tests for `pmp task run`. The live command is covered
//! by the process tests in `tests/task_cli.rs`.

use super::{CleanupRequest, HELP, Invocation, Options, RunsOptions, parse_args};
use crate::application::runs::CleanupOptions;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn help_is_the_default_and_does_not_need_a_task() {
    for invocation in [parse_args(&args(&[])), parse_args(&args(&["--help"]))] {
        assert_eq!(invocation.unwrap(), Invocation::Help);
    }
    assert!(HELP.contains("pmp task run <task_id>"));
}

#[test]
fn parses_the_required_fields_and_the_flags() {
    assert_eq!(
        parse_args(&args(&["run", "42", "--agent", "claude", "--json"])).unwrap(),
        Invocation::Run(Options {
            task_id: 42,
            agent: "claude".to_string(),
            model: None,
            json: true,
            allow_permissions: false,
        })
    );
    assert_eq!(
        parse_args(&args(
            &["run", "--agent=codex", "7", "--allow-permissions",]
        ))
        .unwrap(),
        Invocation::Run(Options {
            task_id: 7,
            agent: "codex".to_string(),
            model: None,
            json: false,
            allow_permissions: true,
        })
    );
}

#[test]
fn parses_a_per_run_model_override() {
    assert_eq!(
        parse_args(&args(&[
            "run", "42", "--agent", "claude", "--model", "opus",
        ]))
        .unwrap(),
        Invocation::Run(Options {
            task_id: 42,
            agent: "claude".to_string(),
            model: Some("opus".to_string()),
            json: false,
            allow_permissions: false,
        })
    );
    let parsed = parse_args(&args(&["run", "42", "--agent=claude", "--model=haiku"])).unwrap();
    let Invocation::Run(options) = parsed else {
        panic!("expected a run");
    };
    assert_eq!(options.model.as_deref(), Some("haiku"));
}

#[test]
fn rejects_missing_or_invalid_arguments() {
    let cases: &[(&[&str], &str)] = &[
        (&["other"], "unknown task command"),
        (&["run", "--agent", "claude"], "missing task id"),
        (&["run", "42"], "--agent <profile> is required"),
        (&["run", "0", "--agent", "claude"], "positive integer"),
        (
            &["run", "-1", "--agent", "claude"],
            "unknown task run option",
        ),
        (&["run", "x", "--agent", "claude"], "not a task id"),
        (
            &["run", "1", "2", "--agent", "claude"],
            "exactly one task id",
        ),
        (&["run", "1", "--agent"], "--agent needs a profile name"),
        (&["run", "1", "--agent", ""], "non-empty"),
        (&["run", "1", "--agent", "a", "--agent", "b"], "only once"),
        (
            &["run", "1", "--agent", "a", "--bogus"],
            "unknown task run option",
        ),
        (
            &["run", "1", "--agent", "a", "--model"],
            "--model needs a model id",
        ),
        (
            &["run", "1", "--agent", "a", "--model", ""],
            "non-empty model id",
        ),
        (
            &["run", "1", "--agent", "a", "--model", "a", "--model", "b"],
            "only once",
        ),
        (
            &["run", "1", "--agent", "a", "--model", "two words"],
            "without spaces",
        ),
    ];
    for (input, expected) in cases {
        let error = parse_args(&args(input)).unwrap_err();
        assert!(error.contains(expected), "{input:?}: {error}");
    }
}

#[test]
fn help_wins_even_after_other_arguments() {
    assert_eq!(
        parse_args(&args(&["run", "42", "--help"])).unwrap(),
        Invocation::Help
    );
}

#[test]
fn parses_runs_and_cleanup_with_their_confirmations() {
    assert_eq!(
        parse_args(&args(&["runs", "42", "--json"])).unwrap(),
        Invocation::Runs(RunsOptions {
            task_id: 42,
            json: true,
        })
    );
    assert_eq!(
        parse_args(&args(&["cleanup", "7"])).unwrap(),
        Invocation::Cleanup(CleanupRequest {
            run_id: 7,
            options: CleanupOptions::default(),
            json: false,
        })
    );
    assert_eq!(
        parse_args(&args(&[
            "cleanup",
            "7",
            "--delete-branch",
            "--discard-commits",
            "--discard-changes",
            "--json",
        ]))
        .unwrap(),
        Invocation::Cleanup(CleanupRequest {
            run_id: 7,
            options: CleanupOptions {
                delete_branch: true,
                discard_changes: true,
                discard_commits: true,
            },
            json: true,
        })
    );
    assert!(HELP.contains("pmp task cleanup <run_id>"));
    assert!(HELP.contains("--discard-commits"));
}

#[test]
fn rejects_unsafe_or_incomplete_cleanup_requests() {
    // Discarding commits only makes sense when the branch is deleted too.
    assert!(parse_args(&args(&["cleanup", "7", "--discard-commits"])).is_err());
    assert!(parse_args(&args(&["cleanup"])).is_err());
    assert!(parse_args(&args(&["cleanup", "7", "8"])).is_err());
    assert!(parse_args(&args(&["cleanup", "7", "--force"])).is_err());
    assert!(parse_args(&args(&["runs"])).is_err());
    assert!(parse_args(&args(&["runs", "0"])).is_err());
    assert!(parse_args(&args(&["runs", "1", "--agent", "x"])).is_err());
}
