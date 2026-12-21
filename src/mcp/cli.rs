// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Command line for `pmp mcp`.
//!
//! The parser is pure so the binary and the tests share exactly the same
//! accepted syntax. `--project` scopes the server to one project and
//! `--read-only` hides and rejects every mutating tool.

/// Help printed by `pmp mcp --help` and after a usage error.
pub const HELP: &str = "\
pmp mcp - Start the MCP server on stdio

Usage:
  pmp mcp [OPTIONS]

Options:
  --project <id>   Restrict tools and resources to this project id
  --run-id <id>    ACP run that owns this server (with --task-id)
  --task-id <id>   Task the run is implementing (with --run-id)
  --read-only      Hide mutating tools and reject their calls
  -h, --help       Print help information

Without --project the server sees every project. Without --read-only it
allows every tool. A project-scoped server cannot create new projects.
--run-id/--task-id mark the server as injected into an ACP run: that
agent cannot mark its own task done (PMP moves it to in_review when the
turn finishes successfully).
";

/// Server access options resolved from the command line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct McpOptions {
    /// When set, tools and resources only see this project.
    pub project_id: Option<i64>,
    /// ACP run this server was injected into, when known.
    pub run_id: Option<i64>,
    /// Task that run is implementing, when known.
    pub task_id: Option<i64>,
    /// When set, mutating tools are hidden and rejected.
    pub read_only: bool,
}

/// What `pmp mcp` must do after parsing its arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Help,
    Serve(McpOptions),
}

/// Parses the arguments that follow `pmp mcp`.
///
/// `--project` accepts both `--project 3` and `--project=3`. Repeating an
/// option is an error instead of silently keeping the last value.
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut options = McpOptions::default();
    let mut project_seen = false;
    let mut run_seen = false;
    let mut task_seen = false;
    let mut read_only_seen = false;
    let mut index = 0;

    while let Some(arg) = args.get(index) {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "--read-only" => {
                if read_only_seen {
                    return Err("--read-only was given more than once".to_string());
                }
                read_only_seen = true;
                options.read_only = true;
            }
            "--project" => {
                if project_seen {
                    return Err("--project was given more than once".to_string());
                }
                project_seen = true;
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| "--project needs a project id".to_string())?;
                options.project_id = Some(parse_project_id(value)?);
            }
            "--run-id" | "--task-id" => {
                let run = arg == "--run-id";
                if (run && run_seen) || (!run && task_seen) {
                    return Err(format!("{arg} was given more than once"));
                }
                if run {
                    run_seen = true;
                } else {
                    task_seen = true;
                }
                index += 1;
                let value = args
                    .get(index)
                    .ok_or_else(|| format!("{arg} needs an id"))?;
                let id = parse_positive_id(value, arg)?;
                if run {
                    options.run_id = Some(id);
                } else {
                    options.task_id = Some(id);
                }
            }
            other if other.starts_with("--run-id=") => {
                if run_seen {
                    return Err("--run-id was given more than once".to_string());
                }
                run_seen = true;
                options.run_id = Some(parse_positive_id(&other["--run-id=".len()..], "--run-id")?);
            }
            other if other.starts_with("--task-id=") => {
                if task_seen {
                    return Err("--task-id was given more than once".to_string());
                }
                task_seen = true;
                options.task_id = Some(parse_positive_id(
                    &other["--task-id=".len()..],
                    "--task-id",
                )?);
            }
            other if other.starts_with("--project=") => {
                if project_seen {
                    return Err("--project was given more than once".to_string());
                }
                project_seen = true;
                let value = &other["--project=".len()..];
                options.project_id = Some(parse_project_id(value)?);
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option '{other}'"));
            }
            other => return Err(format!("unexpected argument '{other}'")),
        }
        index += 1;
    }

    if options.run_id.is_some() != options.task_id.is_some() {
        return Err("--run-id and --task-id must be given together".to_string());
    }
    Ok(Command::Serve(options))
}

fn parse_project_id(value: &str) -> Result<i64, String> {
    parse_positive_id(value, "--project")
}

fn parse_positive_id(value: &str, option: &str) -> Result<i64, String> {
    value
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| format!("{option} needs a positive integer id"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn no_arguments_serves_every_project_read_write() {
        assert_eq!(parse_args(&[]), Ok(Command::Serve(McpOptions::default())));
    }

    #[test]
    fn parses_project_in_both_forms() {
        let spaced = parse_args(&args(&["--project", "3"])).unwrap();
        let joined = parse_args(&args(&["--project=3"])).unwrap();
        let expected = Command::Serve(McpOptions {
            project_id: Some(3),
            ..McpOptions::default()
        });
        assert_eq!(spaced, expected);
        assert_eq!(joined, expected);
    }

    #[test]
    fn parses_read_only_combined_with_project() {
        assert_eq!(
            parse_args(&args(&["--read-only", "--project", "7"])).unwrap(),
            Command::Serve(McpOptions {
                project_id: Some(7),
                read_only: true,
                ..McpOptions::default()
            })
        );
    }

    #[test]
    fn help_short_circuits_the_rest() {
        assert_eq!(
            parse_args(&args(&["--project", "3", "--help", "--bogus"])).unwrap(),
            Command::Help
        );
        assert_eq!(parse_args(&args(&["-h"])).unwrap(), Command::Help);
    }

    #[test]
    fn rejects_missing_invalid_and_repeated_values() {
        assert!(parse_args(&args(&["--project"])).is_err());
        assert!(parse_args(&args(&["--project", "0"])).is_err());
        assert!(parse_args(&args(&["--project", "-1"])).is_err());
        assert!(parse_args(&args(&["--project", "abc"])).is_err());
        assert!(parse_args(&args(&["--project=abc"])).is_err());
        assert!(parse_args(&args(&["--project", "1", "--project=2"])).is_err());
        assert!(parse_args(&args(&["--read-only", "--read-only"])).is_err());
        assert!(parse_args(&args(&["--run-id"])).is_err());
        assert!(parse_args(&args(&["--run-id", "0", "--task-id", "1"])).is_err());
        assert!(parse_args(&args(&["--run-id", "1"])).is_err());
        assert!(parse_args(&args(&["--task-id", "1"])).is_err());
        assert!(parse_args(&args(&["--run-id", "1", "--task-id", "2", "--run-id", "3"])).is_err());
    }

    #[test]
    fn parses_the_injected_run_context() {
        assert_eq!(
            parse_args(&args(&["--project", "3", "--run-id", "7", "--task-id=9"])).unwrap(),
            Command::Serve(McpOptions {
                project_id: Some(3),
                run_id: Some(7),
                task_id: Some(9),
                read_only: false,
            })
        );
    }

    #[test]
    fn rejects_unknown_options_and_positional_arguments() {
        assert_eq!(
            parse_args(&args(&["--bogus"])).unwrap_err(),
            "unknown option '--bogus'"
        );
        assert_eq!(
            parse_args(&args(&["extra"])).unwrap_err(),
            "unexpected argument 'extra'"
        );
    }

    #[test]
    fn help_documents_every_option() {
        assert!(HELP.contains("--project <id>"));
        assert!(HELP.contains("--read-only"));
        assert!(HELP.contains("--run-id"));
        assert!(HELP.contains("--task-id"));
        assert!(HELP.contains("pmp mcp"));
    }
}
