// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `pmp release-notes`: render the release notes of a version as Markdown.
//!
//! Without `--output` the document goes to stdout, so it can be piped into
//! `gh release create` or a file. The command never starts the TUI or the MCP
//! server; one invocation is a value ([`Outcome`]) that tests can inspect.

use std::path::PathBuf;

use crate::application::release_notes;
use crate::config::Config;
use crate::db::repository::Repository;
use crate::db::sqlite::SqliteRepository;
use crate::domain::error::AppError;
use crate::paths::Paths;
use crate::snapshot_cli::{Outcome, write_atomically};

/// Help printed by `pmp release-notes`, `-h` and `--help`.
pub const HELP: &str = include_str!("release_cli/help.txt");

/// Production entry point: resolves the configuration and the store, runs the
/// command and prints the outcome. Help is answered before opening the store,
/// so `pmp release-notes --help` never migrates or backs up the database.
pub fn run(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => {
            print!("{HELP}");
            return 0;
        }
        _ => {}
    }
    let config = Config::load();
    let paths = match Paths::discover() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("pmp release-notes: {error}");
            return 1;
        }
    };
    if let Err(error) = paths.ensure_data_dir() {
        eprintln!("pmp release-notes: create data directory: {error}");
        return 1;
    }
    let repo = match SqliteRepository::open_with(&paths.db_path, config.database.busy) {
        Ok(repo) => repo,
        Err(error) => {
            eprintln!("pmp release-notes: {error}");
            return 1;
        }
    };
    let outcome = run_with(&repo, args);
    print!("{}", outcome.stdout);
    eprint!("{}", outcome.stderr);
    outcome.code
}

/// Runs one `pmp release-notes` invocation against `repo`.
pub fn run_with(repo: &dyn Repository, args: &[String]) -> Outcome {
    if args.is_empty() {
        return Outcome::ok(HELP);
    }
    let mut version_id: Option<i64> = None;
    let mut summary_id: Option<i64> = None;
    let mut output: Option<PathBuf> = None;

    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-h" | "--help" | "help" => return Outcome::ok(HELP),
            "--summary" | "-s" => match rest.next().and_then(|id| id.parse::<i64>().ok()) {
                Some(id) if id > 0 => summary_id = Some(id),
                _ => {
                    return Outcome::failure(
                        "--summary needs a positive summary id\n\nUsage: pmp release-notes <version_id> [--summary <id>] [--output <path>]",
                    );
                }
            },
            "--output" | "-o" => match rest.next() {
                Some(path) => output = Some(PathBuf::from(path)),
                None => {
                    return Outcome::failure(
                        "--output needs a path\n\nUsage: pmp release-notes <version_id> [--summary <id>] [--output <path>]",
                    );
                }
            },
            option if option.starts_with('-') => {
                return Outcome::failure(format!(
                    "unknown option '{option}'\n\nUsage: pmp release-notes <version_id> [--summary <id>] [--output <path>]"
                ));
            }
            value => {
                if version_id.is_some() {
                    return Outcome::failure(
                        "release-notes takes exactly one version id\n\nUsage: pmp release-notes <version_id> [--summary <id>] [--output <path>]",
                    );
                }
                match value.parse::<i64>() {
                    Ok(id) if id > 0 => version_id = Some(id),
                    _ => {
                        return Outcome::failure(format!(
                            "invalid version id '{value}'\n\nUsage: pmp release-notes <version_id> [--summary <id>] [--output <path>]"
                        ));
                    }
                }
            }
        }
    }

    let Some(version_id) = version_id else {
        return Outcome::failure(
            "missing version id\n\nUsage: pmp release-notes <version_id> [--summary <id>] [--output <path>]",
        );
    };

    match release_notes::render(repo, version_id, summary_id) {
        Ok(markdown) => match output {
            Some(path) => match write_atomically(&path, &markdown) {
                Ok(()) => Outcome::ok(format!("release notes written: {}\n", path.display())),
                Err(error) => Outcome::failure(format!("cannot write the release notes: {error}")),
            },
            None => Outcome::ok(markdown),
        },
        Err(AppError::NotFound) => Outcome::failure("version or summary not found"),
        Err(error) => Outcome::failure(format!("cannot generate the release notes: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use crate::db::repository::{ProjectRepository, TaskRepository, VersionRepository};
    use crate::db::stub::StubRepository;
    use crate::domain::task::{Priority, Status};

    use super::{HELP, run_with};

    fn repo_with_version() -> (StubRepository, i64) {
        let repo = StubRepository::default();
        let project_id = repo.create_project("PMP", "", None).unwrap().id.unwrap();
        let version_id = repo
            .create_version(project_id, "1.0.0", "")
            .unwrap()
            .id
            .unwrap();
        repo.create_task(
            project_id,
            version_id,
            "Done task",
            "",
            Status::Done,
            Priority::High,
        )
        .unwrap();
        repo.create_task(
            project_id,
            version_id,
            "Todo task",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        (repo, version_id)
    }

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn help_is_available_without_a_store() {
        for flag in ["-h", "--help", "help"] {
            let outcome = run_with(&StubRepository::default(), &args(&[flag]));
            assert_eq!(outcome.code, 0);
            assert_eq!(outcome.stdout, HELP);
        }
        assert_eq!(run_with(&StubRepository::default(), &args(&[])).code, 0);
    }

    #[test]
    fn renders_the_markdown_to_stdout() {
        let (repo, version_id) = repo_with_version();
        let outcome = run_with(&repo, &args(&[&version_id.to_string()]));
        assert_eq!(outcome.code, 0, "{}", outcome.stderr);
        assert!(outcome.stdout.starts_with("# PMP 1.0.0\n"));
        assert!(outcome.stdout.contains("## Changelog entry"));
    }

    #[test]
    fn writes_the_markdown_to_the_output_path() {
        let (repo, version_id) = repo_with_version();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.md");
        let outcome = run_with(
            &repo,
            &args(&[&version_id.to_string(), "--output", path.to_str().unwrap()]),
        );
        assert_eq!(outcome.code, 0, "{}", outcome.stderr);
        assert!(outcome.stdout.contains("release notes written"));
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.starts_with("# PMP 1.0.0\n"));
    }

    #[test]
    fn usage_errors_are_reported() {
        let repo = StubRepository::default();
        for values in [
            vec!["-x"],
            vec!["abc"],
            vec!["1", "2"],
            vec!["1", "--summary"],
            vec!["1", "--output"],
            vec!["1", "--summary", "0"],
        ] {
            let outcome = run_with(&repo, &args(&values));
            assert_eq!(outcome.code, 1, "{values:?}: {}", outcome.stderr);
            assert!(!outcome.stderr.is_empty(), "{values:?}");
        }
    }

    #[test]
    fn missing_records_are_reported() {
        let (repo, version_id) = repo_with_version();
        let outcome = run_with(&repo, &args(&["999"]));
        assert_eq!(outcome.code, 1);
        assert!(outcome.stderr.contains("not found"));

        let outcome = run_with(&repo, &args(&[&version_id.to_string(), "-s", "999"]));
        assert_eq!(outcome.code, 1);
        assert!(outcome.stderr.contains("not found"));
    }
}
