// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `pmp agents`: configure and verify ACP agents.
//!
//! Today this is `pmp agents test [PROFILE]`, a real handshake instead of the
//! lighter executable check in `pmp doctor`: it launches the agent, sends
//! `initialize`, validates the ACP version, reports the agent identity and
//! closes the process. The simulated agent and process tests cover the success,
//! error and timeout paths; nothing here installs software or reads secrets.
//!
//! The profile `env` table can hold credentials, so every message is scrubbed
//! of those values (and of terminal escapes) before it reaches the terminal.

use std::time::Duration;

use crate::acp::AcpClient;
use crate::acp::catalog::{self, CatalogEntry};
use crate::acp::profiles;
use crate::acp::protocol::InitializeResponse;
use crate::config::{AgentProfile, Config};
use crate::domain::error::{AppError, ErrorCode};

/// Help printed by `pmp agents`, `pmp agents -h` and unknown subcommands.
pub const HELP: &str = include_str!("agents_cli/help.txt");

/// Deadline for one agent handshake. Long enough for a cold start, short
/// enough that a hung agent does not block the command.
pub const TEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Exit code and streams of one invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    fn ok(stdout: impl Into<String>) -> Self {
        Self {
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn failure(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            stdout: String::new(),
            stderr: format!("{}\n", message.into()),
        }
    }
}

/// Production entry point: prints the outcome and returns the exit code.
pub async fn run(config: &Config, args: &[String]) -> i32 {
    let outcome = run_with(config, args, TEST_TIMEOUT).await;
    print!("{}", outcome.stdout);
    eprint!("{}", outcome.stderr);
    outcome.code
}

/// Runs one `pmp agents` invocation with an explicit handshake timeout, so
/// tests do not wait for the production deadline.
async fn run_with(config: &Config, args: &[String], timeout: Duration) -> Outcome {
    match args.first().map(String::as_str) {
        Some("test") => test(config, args.get(1).map(String::as_str), timeout).await,
        None | Some("-h" | "--help" | "help") => Outcome::ok(HELP),
        Some(other) => Outcome::failure(format!("unknown agents command '{other}'\n\n{HELP}")),
    }
}

async fn test(config: &Config, name: Option<&str>, timeout: Duration) -> Outcome {
    let selected: Vec<(&str, &AgentProfile)> = match name {
        Some(name) => match profiles::resolve(config, name) {
            Ok(profile) => vec![(name.trim(), profile)],
            Err(error) => return Outcome::failure(error.user_message()),
        },
        None if config.agents.is_empty() => {
            return Outcome::failure(
                "no agent profiles are configured; add [agents.<name>] with a command to \
                 config.toml, or configure one with 'pmp agents setup'",
            );
        }
        None => config
            .agents
            .iter()
            .map(|(name, profile)| (name.as_str(), profile))
            .collect(),
    };

    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut failed = 0;
    for (name, profile) in &selected {
        match check(name, profile, timeout).await {
            Ok(report) => {
                let line = format!("{name}: ok - {}\n", report.render());
                stdout.push_str(&sanitize(&line, profile));
            }
            Err(message) => {
                failed += 1;
                let line = format!("{name}: failed\n  {message}\n");
                stderr.push_str(&sanitize(&line, profile));
            }
        }
    }
    let passed = selected.len() - failed;
    stdout.push_str(&format!(
        "{} profile(s) tested: {passed} ok, {failed} failed\n",
        selected.len()
    ));
    Outcome {
        code: if failed == 0 { 0 } else { 1 },
        stdout,
        stderr,
    }
}

/// What a successful handshake reports.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Report {
    label: String,
    protocol: u32,
    auth: Vec<String>,
}

impl Report {
    fn new(response: InitializeResponse) -> Self {
        Self {
            label: response.agent_label(),
            protocol: response.protocol_version,
            auth: response
                .auth_methods
                .iter()
                .map(|method| method.name.clone())
                .collect(),
        }
    }

    fn render(&self) -> String {
        let mut text = format!("{} (ACP v{})", self.label, self.protocol);
        if !self.auth.is_empty() {
            text.push_str(&format!(
                "; authentication available: {}",
                self.auth.join(", ")
            ));
        }
        text
    }
}

/// Launches `profile`, checks the handshake and closes the process. The
/// returned message is actionable; `test` sanitizes it before printing.
async fn check(name: &str, profile: &AgentProfile, timeout: Duration) -> Result<Report, String> {
    let client = match AcpClient::launch(profile).await {
        Ok(client) => client,
        Err(error) => return Err(describe_failure(name, profile, &error)),
    };
    check_connected(client, timeout)
        .await
        .map_err(|error| describe_failure(name, profile, &error))
}

/// The part that only needs a connection, so the simulated agent can exercise
/// it without a child process. Shutdown always runs: on success, on an agent
/// error and after a timeout.
async fn check_connected(client: AcpClient, timeout: Duration) -> Result<Report, AppError> {
    let client = client.with_request_timeout(timeout);
    let result = client.initialize().await;
    client.shutdown().await;
    result.map(Report::new)
}

/// Turns an agent failure into a message that says what the user can do. The
/// raw error never contains profile `env` values, but the catalog hint and the
/// auth heuristic make a failure diagnosable without reading the source.
fn describe_failure(name: &str, profile: &AgentProfile, error: &AppError) -> String {
    let mut message = error.user_message();
    let lower = message.to_ascii_lowercase();
    if lower.contains("timed out") {
        message.push_str(
            "; the agent did not answer initialize: check that the command starts an ACP \
             server over stdio and that it is already authenticated",
        );
    } else if lower.contains("connection closed") || lower.contains("closed") {
        message.push_str(
            "; the agent exited during the handshake: check the command and args, and run \
             it once outside pmp to see its output",
        );
    } else if lower.contains("invalid") {
        message.push_str(
            "; the agent did not speak ACP: check that the command enables ACP mode \
             (for example --acp or acp)",
        );
    } else if lower.contains("was not found in path") {
        message.push_str(&install_hint(catalog_entry(name, profile)));
    }
    if error.code() != ErrorCode::AgentUnavailable && looks_like_authentication(&lower) {
        message.push_str(
            "; this may be an authentication problem: run the agent once outside pmp to \
             log in, or configure its API key in config.toml",
        );
    }
    message
}

fn catalog_entry(name: &str, profile: &AgentProfile) -> Option<&'static CatalogEntry> {
    catalog::find(name).or_else(|| {
        catalog::CATALOG
            .iter()
            .find(|entry| entry.owns_command(&profile.command))
    })
}

fn install_hint(entry: Option<&'static CatalogEntry>) -> String {
    match entry {
        Some(entry) => match entry.install_command {
            Some(command) => format!("; install it with `{command}` or see {}", entry.install_url),
            None => format!("; see {}", entry.install_url),
        },
        None => String::new(),
    }
}

/// Best effort: an agent that rejects `initialize` because of a login usually
/// names authentication in its error message.
fn looks_like_authentication(lowercase: &str) -> bool {
    [
        "auth",
        "login",
        "log in",
        "unauthorized",
        "credential",
        "api key",
        "api-key",
        "token",
    ]
    .iter()
    .any(|needle| lowercase.contains(needle))
}

/// Removes terminal escapes and any profile `env` value from the text before
/// it is printed: the env table is where credentials live.
fn sanitize(text: &str, profile: &AgentProfile) -> String {
    let mut cleaned = strip_ansi(text);
    for value in profile.env.values() {
        // Short values would redact ordinary words; credentials are longer.
        if value.len() >= 4 {
            cleaned = cleaned.replace(value, "***");
        }
    }
    cleaned
}

/// Drops CSI escapes (`ESC [ ... final byte`), enough for agent output.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\u{1b}' {
            out.push(ch);
            continue;
        }
        if chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) {
                    break;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
