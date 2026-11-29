// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Parsing and rendering tests for `pmp task run`. The live command is covered
//! by the process tests in `tests/task_cli.rs`.

use super::{HELP, Invocation, Options, parse_args};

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
            json: false,
            allow_permissions: true,
        })
    );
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
