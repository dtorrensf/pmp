// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `pmp agents`: configure and verify ACP agents.
//!
//! * `pmp agents setup` creates or updates an `[agents.<name>]` profile from
//!   the local catalog or from a custom command, after showing the detected
//!   agents, the resulting profile and asking for confirmation. It never
//!   installs software, never asks for tokens and never touches `env`.
//! * `pmp agents test [PROFILE]` is a real handshake instead of the lighter
//!   executable check in `pmp doctor`: it launches the agent, sends
//!   `initialize`, validates the ACP version, reports the agent identity and
//!   closes the process.
//!
//! The simulated agent and process tests cover the success, error and timeout
//! paths of the handshake. The profile `env` table can hold credentials, so
//! every message is scrubbed of those values (and of terminal escapes) before
//! it reaches the terminal.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

use crate::acp::AcpClient;
use crate::acp::catalog::{self, CatalogEntry, Detection, Platform, State};
use crate::acp::profiles;
use crate::acp::protocol::InitializeResponse;
use crate::config::{self, AgentProfile, Config};
use crate::config_file::{self, Change, Existing, Profile};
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
        Some("setup") => setup_command(config, &args[1..]).await,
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

/// Usage shown with every `setup` argument error.
const SETUP_USAGE: &str = "usage: pmp agents setup [--agent <id>] [--name <name>] \
[--command <command>] [--args <toml-array>] [--yes] [--dry-run]";

/// Production `pmp agents setup`: resolves `config.toml` and talks to the
/// terminal.
async fn setup_command(config: &Config, args: &[String]) -> Outcome {
    let Some(config_file) = crate::paths::config_dir().map(|dir| dir.join(config::CONFIG_FILE))
    else {
        return Outcome::failure(
            "pmp agents setup: no config directory is known; set XDG_CONFIG_HOME or HOME",
        );
    };
    let path = std::env::var_os("PATH");
    setup_with(
        config,
        &config_file,
        args,
        path.as_deref(),
        Some(TEST_TIMEOUT),
        &mut TerminalConsole,
    )
    .await
}

/// Parsed `pmp agents setup` flags.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct SetupArgs {
    agent: Option<String>,
    name: Option<String>,
    command: Option<String>,
    args: Option<String>,
    yes: bool,
    dry_run: bool,
}

enum SetupCommand {
    Help,
    Options(SetupArgs),
}

fn parse_setup_args(args: &[String]) -> Result<SetupCommand, String> {
    let mut options = SetupArgs::default();
    let mut seen = BTreeSet::new();
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].clone();
        let (flag, inline) = match argument.split_once('=') {
            Some((flag, value)) => (flag.to_string(), Some(value.to_string())),
            None => (argument.clone(), None),
        };
        match flag.as_str() {
            "-h" | "--help" | "help" => return Ok(SetupCommand::Help),
            "--yes" | "--dry-run" => {
                if inline.is_some() {
                    return Err(format!("{flag} takes no value\n\n{SETUP_USAGE}"));
                }
                if flag == "--yes" {
                    options.yes = true;
                } else {
                    options.dry_run = true;
                }
            }
            "--agent" | "--name" | "--command" | "--args" => {
                let value = match inline {
                    Some(value) => value,
                    None => {
                        index += 1;
                        args.get(index)
                            .cloned()
                            .ok_or_else(|| format!("{flag} needs a value\n\n{SETUP_USAGE}"))?
                    }
                };
                if !seen.insert(flag.clone()) {
                    return Err(format!("{flag} was given more than once\n\n{SETUP_USAGE}"));
                }
                match flag.as_str() {
                    "--agent" => options.agent = Some(value),
                    "--name" => options.name = Some(value),
                    "--command" => options.command = Some(value),
                    _ => options.args = Some(value),
                }
            }
            other => {
                return Err(format!("unknown setup option '{other}'\n\n{SETUP_USAGE}"));
            }
        }
        index += 1;
    }
    Ok(SetupCommand::Options(options))
}

/// The terminal reads and writes used by the assistant. Tests substitute a
/// scripted implementation, which is also how the interactive branches are
/// covered without a real TTY.
trait Console {
    fn is_terminal(&self) -> bool;
    /// Prints `prompt` and returns the answer, or `None` at end of input.
    fn prompt(&mut self, prompt: &str) -> Result<Option<String>, String>;
}

struct TerminalConsole;

impl Console for TerminalConsole {
    fn is_terminal(&self) -> bool {
        std::io::stdin().is_terminal()
    }

    fn prompt(&mut self, prompt: &str) -> Result<Option<String>, String> {
        print!("{prompt}");
        std::io::stdout()
            .flush()
            .map_err(|error| format!("cannot write to the terminal: {error}"))?;
        let mut line = String::new();
        match std::io::stdin().read_line(&mut line) {
            Ok(0) => Ok(None),
            Ok(_) => Ok(Some(line.trim_end_matches(['\n', '\r']).to_string())),
            Err(error) => Err(format!("cannot read the answer: {error}")),
        }
    }
}

enum Target {
    Catalog(&'static CatalogEntry),
    Custom,
}

/// Testable core of `pmp agents setup`. `path` is the `PATH` used to detect
/// installed agents, so tests do not depend on the machine; `timeout` enables
/// the handshake check after a write (`None` disables it in unit tests).
async fn setup_with(
    config: &Config,
    config_file: &Path,
    args: &[String],
    path: Option<&OsStr>,
    timeout: Option<Duration>,
    console: &mut dyn Console,
) -> Outcome {
    let options = match parse_setup_args(args) {
        Ok(SetupCommand::Help) => return Outcome::ok(HELP),
        Ok(SetupCommand::Options(options)) => options,
        Err(error) => return Outcome::failure(error),
    };
    let interactive = console.is_terminal();
    if !interactive && !options.dry_run && !options.yes {
        return Outcome::failure(format!(
            "pmp agents setup needs an interactive terminal or --yes to write; \
             add --agent <id> --yes (or --dry-run to preview)\n\n{SETUP_USAGE}"
        ));
    }
    if !interactive && options.agent.is_none() {
        return Outcome::failure(format!(
            "pmp agents setup needs --agent <id> when stdin is not a terminal\n\n{SETUP_USAGE}"
        ));
    }
    if options.agent.as_deref() != Some("custom")
        && (options.command.is_some() || options.args.is_some())
    {
        return Outcome::failure(format!(
            "--command and --args are only valid with --agent custom\n\n{SETUP_USAGE}"
        ));
    }

    let detections = catalog::detect_with(config, path);
    let target = match resolve_target(&options, &detections, interactive, console) {
        Ok(target) => target,
        Err(error) => return Outcome::failure(error),
    };

    let mut out = String::new();
    let draft = match target {
        Target::Catalog(entry) => {
            let detection = detections
                .iter()
                .find(|detection| detection.entry.id == entry.id)
                .expect("every catalog entry is detected");
            out.push_str(&format!("{}: {}\n", entry.name, detection.state().label()));
            if detection.binary.is_none() {
                out.push_str(&install_instructions(entry));
                if interactive && !options.yes {
                    match ask(console, "Configure it anyway? [y/N]: ") {
                        Ok(Some(answer)) if is_yes(&answer) => {}
                        Ok(_) => return Outcome::ok(format!("{out}nothing was written\n")),
                        Err(error) => return Outcome::failure(error),
                    }
                }
            }
            match catalog_profile(entry, detection, &options, interactive, console) {
                Ok(profile) => profile,
                Err(error) => return Outcome::failure(error),
            }
        }
        Target::Custom => match custom_profile(&options, interactive, console) {
            Ok(profile) => profile,
            Err(error) => return Outcome::failure(error),
        },
    };

    let applied = match apply_profile(
        config_file,
        &draft,
        &options,
        interactive,
        console,
        &mut out,
    ) {
        Ok(applied) => applied,
        Err(error) => return Outcome::failure(error),
    };

    let mut check_result = None;
    let effective = if matches!(applied, Applied::Written(_)) {
        effective_profile(config_file, draft.name()).unwrap_or_else(|| agent_profile(&draft))
    } else {
        agent_profile(&draft)
    };
    if matches!(applied, Applied::Written(_)) {
        let verify = match timeout {
            None => false,
            Some(_) if interactive && !options.yes => {
                match ask(console, "Verify it now with 'pmp agents test'? [Y/n]: ") {
                    Ok(Some(answer)) => answer.trim().is_empty() || is_yes(&answer),
                    Ok(None) => false,
                    Err(error) => return Outcome::failure(error),
                }
            }
            Some(_) => true,
        };
        if verify {
            check_result =
                Some(check(draft.name(), &effective, timeout.unwrap_or(TEST_TIMEOUT)).await);
        }
    }
    out.push_str(&summarize(
        &draft,
        config_file,
        applied,
        check_result.as_ref(),
        &effective,
    ));
    Outcome::ok(out)
}

/// The profile as it now lives in `config.toml`, including any `env` that the
/// write preserved. Verification must use it, and messages are scrubbed with
/// it, so a credential never leaks through a handshake error.
fn effective_profile(config_file: &Path, name: &str) -> Option<AgentProfile> {
    let text = std::fs::read_to_string(config_file).ok()?;
    let config = Config::from_sources(Some(&text), None, |_| None);
    config.agents.get(name).cloned()
}

fn agent_profile(draft: &Profile) -> AgentProfile {
    AgentProfile {
        command: draft.command().to_string(),
        args: draft.args().to_vec(),
        env: Default::default(),
        model: None,
    }
}

/// What `apply_profile` did, so setup can decide about verification and the
/// final summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Applied {
    Unchanged,
    Written(Change),
    Declined,
    DryRun,
}

/// The final block: profile, file, handshake result and the next step in the
/// TUI. A failed check never undoes the saved profile.
fn summarize(
    draft: &Profile,
    config_file: &Path,
    applied: Applied,
    check_result: Option<&Result<Report, String>>,
    effective: &AgentProfile,
) -> String {
    match applied {
        Applied::Written(_) => {
            let mut text = String::from("Summary:\n");
            text.push_str(&format!(
                "  profile: {}\n  file: {}\n",
                draft.name(),
                config_file.display()
            ));
            match check_result {
                Some(Ok(report)) => {
                    text.push_str(&format!("  ACP check: ok - {}\n", report.render()));
                }
                Some(Err(message)) => {
                    text.push_str("  ACP check: failed\n");
                    for line in sanitize(message, effective).lines() {
                        text.push_str(&format!("    {line}\n"));
                    }
                    text.push_str(&format!(
                        "  The profile was saved; fix the above and run 'pmp agents test {}'.\n",
                        draft.name()
                    ));
                }
                None => text.push_str("  ACP check: not run\n"),
            }
            text.push_str(&format!(
                "  Next: run 'pmp agents test {}', then press 'i' on a task in the TUI \
                 to use it.\n",
                draft.name()
            ));
            text
        }
        Applied::Unchanged => format!(
            "Next: run 'pmp agents test {}', then press 'i' on a task in the TUI.\n",
            draft.name()
        ),
        Applied::Declined | Applied::DryRun => String::new(),
    }
}

fn resolve_target(
    options: &SetupArgs,
    detections: &[Detection],
    interactive: bool,
    console: &mut dyn Console,
) -> Result<Target, String> {
    if let Some(agent) = options.agent.as_deref() {
        if agent == "custom" {
            return Ok(Target::Custom);
        }
        return catalog::find(agent).map(Target::Catalog).ok_or_else(|| {
            let ids: Vec<&str> = catalog::CATALOG.iter().map(|entry| entry.id).collect();
            format!(
                "unknown agent '{}'; supported agents: {} (or 'custom')",
                agent.trim(),
                ids.join(", ")
            )
        });
    }
    if !interactive {
        return Err(format!(
            "pmp agents setup needs --agent <id> when stdin is not a terminal\n\n{SETUP_USAGE}"
        ));
    }
    choose_agent(detections, console)
}

fn choose_agent(detections: &[Detection], console: &mut dyn Console) -> Result<Target, String> {
    // Prefer an installed agent that is not configured yet: that is the most
    // likely reason to run the assistant.
    let default = detections
        .iter()
        .position(|detection| detection.state() == State::InstalledWithoutProfile)
        .or_else(|| {
            detections
                .iter()
                .position(|detection| detection.binary.is_some())
        })
        .unwrap_or(0);
    let mut menu = String::from("Available agents:\n");
    for (index, detection) in detections.iter().enumerate() {
        menu.push_str(&format!(
            "  {}) {} ({}) - {}\n",
            index + 1,
            detection.entry.name,
            detection.entry.id,
            detection.state().label()
        ));
    }
    menu.push_str("  c) Custom agent\n");

    let Some(answer) = ask(
        console,
        &format!("{menu}Choose an agent (default -> {}): ", default + 1),
    )?
    else {
        return Err("cancelled: no agent was chosen".to_string());
    };
    if let Some(target) = parse_choice(answer.trim(), detections, default) {
        return Ok(target);
    }
    // One retry keeps a typo from aborting the assistant, without hiding the
    // menu in a long loop.
    let retry = ask(
        console,
        &format!(
            "Unknown choice '{}'; enter a number, an id or 'c'.\nChoose an agent: ",
            answer.trim()
        ),
    )?;
    match retry {
        Some(retry) => parse_choice(retry.trim(), detections, default)
            .ok_or_else(|| format!("'{}' is not a known choice", retry.trim())),
        None => Err("cancelled: no agent was chosen".to_string()),
    }
}

fn parse_choice(answer: &str, detections: &[Detection], default: usize) -> Option<Target> {
    if answer.is_empty() {
        return Some(Target::Catalog(detections[default].entry));
    }
    if answer.eq_ignore_ascii_case("c") || answer.eq_ignore_ascii_case("custom") {
        return Some(Target::Custom);
    }
    if let Ok(number) = answer.parse::<usize>()
        && (1..=detections.len()).contains(&number)
    {
        return Some(Target::Catalog(detections[number - 1].entry));
    }
    catalog::find(answer).map(Target::Catalog)
}

fn catalog_profile(
    entry: &'static CatalogEntry,
    detection: &Detection,
    options: &SetupArgs,
    interactive: bool,
    console: &mut dyn Console,
) -> Result<Profile, String> {
    let default_name = detection
        .profiles
        .first()
        .cloned()
        .unwrap_or_else(|| entry.id.to_string());
    let command = entry.executables[0];
    let args: Vec<String> = entry
        .args_for(Platform::current())
        .iter()
        .map(|arg| arg.to_string())
        .collect();

    let mut proposed = options.name.clone().unwrap_or_else(|| default_name.clone());
    let mut error: Option<String> = None;
    loop {
        let name = if interactive {
            let prompt = match &error {
                Some(error) => format!("{error}\nProfile name [{proposed}]: "),
                None => format!("Profile name [{proposed}]: "),
            };
            match ask(console, &prompt)? {
                Some(answer) if !answer.trim().is_empty() => answer.trim().to_string(),
                Some(_) => proposed.clone(),
                None => return Err("cancelled: no profile name was provided".to_string()),
            }
        } else {
            proposed.clone()
        };
        match Profile::new(name, command, args.clone()) {
            Ok(profile) => return Ok(profile),
            Err(message) if interactive => {
                // Keep the name and ask again; the command and args come from
                // the catalog and are already valid.
                proposed = default_name.clone();
                error = Some(message);
            }
            Err(message) => return Err(message),
        }
    }
}

fn custom_profile(
    options: &SetupArgs,
    interactive: bool,
    console: &mut dyn Console,
) -> Result<Profile, String> {
    let name = required_option(
        options.name.clone(),
        "custom agents need --name",
        interactive,
        console,
        "Profile name: ",
    )?;
    let command = required_option(
        options.command.clone(),
        "custom agents need --command",
        interactive,
        console,
        "Command: ",
    )?;
    let args = match options.args.clone() {
        Some(raw) => config_file::parse_args(&raw)?,
        None if interactive => {
            let mut error: Option<String> = None;
            loop {
                let prompt = match &error {
                    Some(error) => format!("{error}\nArgs [\"--acp\"]: "),
                    None => "Args (TOML array) [\"--acp\"]: ".to_string(),
                };
                let Some(answer) = ask(console, &prompt)? else {
                    return Err("cancelled: no args were provided".to_string());
                };
                let raw = if answer.trim().is_empty() {
                    "[]"
                } else {
                    answer.trim()
                };
                match config_file::parse_args(raw) {
                    Ok(args) => break args,
                    Err(message) => error = Some(message),
                }
            }
        }
        None => Vec::new(),
    };
    Profile::new(name, command, args)
}

fn required_option(
    option: Option<String>,
    missing: &str,
    interactive: bool,
    console: &mut dyn Console,
    prompt: &str,
) -> Result<String, String> {
    if let Some(value) = option {
        return Ok(value);
    }
    if !interactive {
        return Err(format!("{missing}\n\n{SETUP_USAGE}"));
    }
    let mut error: Option<String> = None;
    loop {
        let question = match &error {
            Some(error) => format!("{error}\n{prompt}"),
            None => prompt.to_string(),
        };
        let Some(answer) = ask(console, &question)? else {
            return Err("cancelled".to_string());
        };
        if !answer.trim().is_empty() {
            return Ok(answer.trim().to_string());
        }
        error = Some("the value cannot be empty".to_string());
    }
}

fn apply_profile(
    config_file: &Path,
    draft: &Profile,
    options: &SetupArgs,
    interactive: bool,
    console: &mut dyn Console,
    out: &mut String,
) -> Result<Applied, String> {
    let inspection =
        config_file::plan_agent_profile(config_file, draft.clone(), Existing::Preserve)?;
    match inspection.change() {
        Change::Unchanged => {
            out.push_str(&format!(
                "Profile '{}' is already configured; nothing to do.\n",
                draft.name()
            ));
            return Ok(Applied::Unchanged);
        }
        Change::Created => {}
        Change::Skipped => {
            if options.dry_run || options.yes {
                // The preview or the write below already reflects the replace.
            } else if interactive {
                out.push_str(&format!(
                    "Profile '{}' already exists with a different command or args.\n",
                    draft.name()
                ));
                match ask(
                    console,
                    "Overwrite command and args? env and comments are kept. [y/N]: ",
                )? {
                    Some(answer) if is_yes(&answer) => {}
                    Some(_) => {
                        out.push_str("Nothing was written.\n");
                        return Ok(Applied::Declined);
                    }
                    None => return Err("cancelled: nothing was written".to_string()),
                }
            } else {
                return Err(format!(
                    "profile '{}' already exists with a different command or args; \
                     rerun with --yes to overwrite it (env is preserved)",
                    draft.name()
                ));
            }
        }
        Change::Updated => {}
    }

    // `Replace` also covers a fresh profile; only this policy lets the preview
    // show what a dry run would write over an existing profile.
    let plan = config_file::plan_agent_profile(config_file, draft.clone(), Existing::Replace)?;
    if options.dry_run {
        out.push_str("Profile:\n");
        out.push_str(&plan.preview());
        out.push_str(&format!(
            "\nWould write to {} (dry run: nothing written)\n",
            plan.path().display()
        ));
        return Ok(Applied::DryRun);
    }
    if interactive && !options.yes {
        match ask(
            console,
            &format!(
                "Profile:\n{}\nWrite it to {}? [Y/n]: ",
                plan.preview(),
                plan.path().display()
            ),
        )? {
            Some(answer) if answer.trim().is_empty() || is_yes(&answer) => {}
            Some(_) => {
                out.push_str("Nothing was written.\n");
                return Ok(Applied::Declined);
            }
            None => return Err("cancelled: nothing was written".to_string()),
        }
    }
    if !interactive {
        out.push_str("Profile:\n");
        out.push_str(&plan.preview());
        out.push('\n');
    }
    let change = plan.commit()?;
    match change {
        Change::Created => out.push_str(&format!(
            "Created profile '{}' in {}.\n",
            draft.name(),
            config_file.display()
        )),
        Change::Updated => out.push_str(&format!(
            "Updated command and args of profile '{}' in {} (env and comments preserved).\n",
            draft.name(),
            config_file.display()
        )),
        Change::Unchanged | Change::Skipped => {}
    }
    Ok(Applied::Written(change))
}

fn install_instructions(entry: &CatalogEntry) -> String {
    let mut text = String::new();
    match entry.install_command {
        Some(command) => text.push_str(&format!("  Install it with: {command}\n")),
        None => text.push_str(&format!("  Installation: {}\n", entry.install_url)),
    }
    text.push_str(&format!(
        "  Documentation: {}\n  pmp agents test will fail until it is installed.\n",
        entry.install_url
    ));
    text
}

fn ask(console: &mut dyn Console, prompt: &str) -> Result<Option<String>, String> {
    console.prompt(prompt)
}

fn is_yes(answer: &str) -> bool {
    matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes" | "s" | "si" | "sí"
    )
}

#[cfg(test)]
mod tests;
