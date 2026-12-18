// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for `pmp agents test`: the handshake against the simulated agent, the
//! process lifecycle and the exit codes, with no dependency on installed
//! agents.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::TempDir;

use super::{HELP, Outcome, check_connected, run_with, sanitize, setup_with, strip_ansi};
use crate::acp::protocol::{AgentCapabilities, AuthMethod, InitializeResponse};
use crate::acp::sim::{self, SimOptions};
use crate::config::{AgentProfile, Config};

fn config(toml: &str) -> Config {
    Config::from_sources(Some(toml), None, |_| None)
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn profile(command: &str) -> AgentProfile {
    AgentProfile {
        command: command.to_string(),
        args: Vec::new(),
        env: Default::default(),
        model: None,
    }
}

#[tokio::test]
async fn a_successful_handshake_reports_the_agent_and_its_version() {
    let (client, _agent) = sim::spawn(SimOptions::default()).await;

    let report = check_connected(client, Duration::from_secs(2))
        .await
        .expect("the simulated agent answers initialize");

    assert_eq!(report.label, "simulated 0.0.1");
    assert_eq!(report.protocol, 1);
    assert!(report.render().contains("ACP v1"), "{}", report.render());
    assert!(report.auth.is_empty());
}

#[tokio::test]
async fn the_report_lists_the_authentication_methods() {
    let response = InitializeResponse {
        protocol_version: 1,
        agent_capabilities: AgentCapabilities::default(),
        agent_info: None,
        auth_methods: vec![AuthMethod {
            id: "login".to_string(),
            name: "Log in with a browser".to_string(),
            description: None,
            kind: None,
        }],
    };

    let report = super::Report::new(response);

    assert_eq!(
        report.render(),
        "unknown agent (ACP v1); authentication available: Log in with a browser"
    );
}

#[tokio::test]
async fn an_incompatible_protocol_version_is_refused() {
    let (client, _agent) = sim::spawn(SimOptions {
        protocol_version: 2,
        ..SimOptions::default()
    })
    .await;

    let error = check_connected(client, Duration::from_secs(2))
        .await
        .expect_err("ACP v2 is not v1");

    assert!(error.user_message().contains("ACP v2"), "{error:?}");
}

#[tokio::test]
async fn an_agent_that_never_answers_times_out() {
    let (client, _agent) = sim::spawn(SimOptions {
        hang: true,
        ..SimOptions::default()
    })
    .await;

    let error = check_connected(client, Duration::from_millis(100))
        .await
        .expect_err("a hung agent cannot answer");

    assert!(error.user_message().contains("timed out"), "{error:?}");
}

#[tokio::test]
async fn a_premature_close_is_reported_as_such() {
    let (client, _agent) = sim::spawn(SimOptions {
        die_on_initialize: true,
        ..SimOptions::default()
    })
    .await;

    let error = check_connected(client, Duration::from_secs(2))
        .await
        .expect_err("the agent is gone");

    let message = error.user_message();
    assert!(
        message.contains("closed") || message.contains("connection"),
        "{message}"
    );
}

#[tokio::test]
async fn garbage_is_an_invalid_response() {
    let (client, _agent) = sim::spawn(SimOptions {
        garbage: Some("not json at all".to_string()),
        ..SimOptions::default()
    })
    .await;

    let error = check_connected(client, Duration::from_secs(2))
        .await
        .expect_err("garbage is not an ACP answer");

    assert!(
        error.user_message().contains("invalid"),
        "{:?}",
        error.user_message()
    );
}

#[test]
fn messages_are_scrubbed_of_ansi_and_credential_values() {
    let mut profile = profile("agent");
    profile
        .env
        .insert("API_KEY".to_string(), "super-secret".to_string());
    profile.env.insert("SHORT".to_string(), "abc".to_string());

    let cleaned = sanitize("\u{1b}[31msuper-secret\u{1b}[0m and abc stay", &profile);

    assert_eq!(cleaned, "*** and abc stay");
    assert_eq!(strip_ansi("a\u{1b}[1mb\u{1b}[0mc"), "abc");
}

#[test]
fn the_help_lists_the_subcommand_and_the_exit_codes() {
    assert!(HELP.contains("test [PROFILE]"), "{HELP}");
    assert!(HELP.contains("Exit codes:"), "{HELP}");
    assert!(HELP.ends_with('\n'), "help should end with a newline");
}

#[tokio::test]
async fn without_profiles_the_command_explains_how_to_configure_one() {
    let outcome = run_with(&config(""), &args(&["test"]), Duration::from_secs(1)).await;

    assert_eq!(outcome.code, 1);
    assert!(
        outcome.stderr.contains("no agent profiles are configured"),
        "{outcome:?}"
    );
    assert!(
        outcome.stderr.contains("pmp agents setup"),
        "the message should point at the assistant:\n{outcome:?}"
    );
}

#[tokio::test]
async fn an_unknown_profile_lists_the_configured_ones() {
    let config = config("[agents.codex]\ncommand = \"codex-acp\"\n");

    let outcome = run_with(&config, &args(&["test", "nope"]), Duration::from_secs(1)).await;

    assert_eq!(outcome.code, 1);
    assert!(
        outcome.stderr.contains("unknown agent profile 'nope'"),
        "{outcome:?}"
    );
    assert!(outcome.stderr.contains("codex"), "{outcome:?}");
}

#[tokio::test]
async fn agents_and_help_dispatch_as_documented() {
    let config = config("");
    assert_eq!(
        run_with(&config, &args(&["--help"]), Duration::from_secs(1)).await,
        super::Outcome {
            code: 0,
            stdout: HELP.to_string(),
            stderr: String::new(),
        }
    );
    assert_eq!(
        run_with(&config, &[], Duration::from_secs(1)).await.stdout,
        HELP
    );

    let unknown = run_with(&config, &args(&["nope"]), Duration::from_secs(1)).await;
    assert_eq!(unknown.code, 1);
    assert!(
        unknown.stderr.contains("unknown agents command 'nope'"),
        "{unknown:?}"
    );
}

#[cfg(unix)]
fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join(name);
    let text = format!(
        "#!/bin/sh\nwhile IFS= read -r line; do\n  id=$(printf '%s\\n' \"$line\" | \
         sed -n 's/.*\"id\":\\([0-9][0-9]*\\).*/\\1/p')\n{body}\ndone\n"
    );
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
fn fake_handshake(version: u32) -> String {
    format!(
        "  case \"$line\" in\n    *'\"method\":\"initialize\"'*)\n      \
         printf '{{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{{\"protocolVersion\":{version},\
         \"agentInfo\":{{\"name\":\"fake\",\"title\":\"Fake\",\"version\":\"1.2.3\"}}}}}}\\n' \
         \"$id\"\n      ;;\n  esac"
    )
}

#[cfg(unix)]
fn sandbox() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    (dir, bin)
}

#[cfg(unix)]
#[tokio::test]
async fn a_process_that_speaks_acp_passes_with_exit_code_zero() {
    let (_dir, bin) = sandbox();
    let agent = script(&bin, "fake-acp", &fake_handshake(1));
    let config = config(&format!(
        "[agents.fake]\ncommand = {:?}\n",
        agent.display().to_string()
    ));

    let outcome = run_with(&config, &args(&["test"]), Duration::from_secs(5)).await;

    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        outcome.stdout.contains("fake: ok - fake 1.2.3 (ACP v1)"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome
            .stdout
            .contains("1 profile(s) tested: 1 ok, 0 failed"),
        "{}",
        outcome.stdout
    );
    assert!(outcome.stderr.is_empty(), "{}", outcome.stderr);
}

#[cfg(unix)]
#[tokio::test]
async fn one_failing_profile_makes_the_command_exit_nonzero() {
    let (_dir, bin) = sandbox();
    let good = script(&bin, "good-acp", &fake_handshake(1));
    let bad = script(&bin, "bad-acp", &fake_handshake(2));
    let config = config(&format!(
        "[agents.good]\ncommand = {:?}\n\n[agents.bad]\ncommand = {:?}\n",
        good.display().to_string(),
        bad.display().to_string()
    ));

    let outcome = run_with(&config, &args(&["test"]), Duration::from_secs(5)).await;

    assert_eq!(outcome.code, 1, "{outcome:?}");
    assert!(outcome.stdout.contains("good: ok"), "{}", outcome.stdout);
    assert!(
        outcome
            .stdout
            .contains("2 profile(s) tested: 1 ok, 1 failed"),
        "{}",
        outcome.stdout
    );
    assert!(outcome.stderr.contains("bad: failed"), "{}", outcome.stderr);
    assert!(
        outcome.stderr.contains("ACP v2"),
        "the failure must name the protocol mismatch:\n{}",
        outcome.stderr
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_missing_executable_names_the_catalog_install_command() {
    let config = config("[agents.codex]\ncommand = \"pmp-agent-that-does-not-exist\"\n");

    let outcome = run_with(&config, &args(&["test", "codex"]), Duration::from_secs(2)).await;

    assert_eq!(outcome.code, 1);
    assert!(
        outcome.stderr.contains("was not found in PATH"),
        "{}",
        outcome.stderr
    );
    // The profile is named after a catalog entry, so the message says how to
    // install it instead of leaving the user to search.
    assert!(
        outcome.stderr.contains("npm install -g"),
        "{}",
        outcome.stderr
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_failure_never_echoes_env_values() {
    let (_dir, bin) = sandbox();
    let body = "  case \"$line\" in\n    *'\"method\":\"initialize\"'*)\n      \
                printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"error\":{\"code\":-32603,\
                \"message\":\"login required for super-secret\"}}\\n' \"$id\"\n      ;;\n  esac";
    let agent = script(&bin, "secret-acp", body);
    let config = config(&format!(
        "[agents.fake]\ncommand = {:?}\nenv = {{ API_KEY = \"super-secret\" }}\n",
        agent.display().to_string()
    ));

    let outcome = run_with(&config, &args(&["test"]), Duration::from_secs(5)).await;

    assert_eq!(outcome.code, 1, "{outcome:?}");
    assert!(
        !outcome.stderr.contains("super-secret") && !outcome.stdout.contains("super-secret"),
        "credentials must never be printed:\n{}\n{}",
        outcome.stdout,
        outcome.stderr
    );
    assert!(outcome.stderr.contains("***"), "{}", outcome.stderr);
    assert!(
        outcome
            .stderr
            .to_ascii_lowercase()
            .contains("authentication"),
        "{}",
        outcome.stderr
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_timed_out_agent_is_killed_without_leaving_children() {
    let (dir, bin) = sandbox();
    let pidfile = dir.path().join("agent.pid");
    let body = format!(
        "  case \"$line\" in\n    *'\"method\":\"initialize\"'*)\n      \
         echo $$ > {:?}\n      exec sleep 30\n      ;;\n  esac",
        pidfile.display().to_string()
    );
    let agent = script(&bin, "hang-acp", &body);
    let config = config(&format!(
        "[agents.hang]\ncommand = {:?}\n",
        agent.display().to_string()
    ));

    let outcome = run_with(&config, &args(&["test"]), Duration::from_millis(200)).await;

    assert_eq!(outcome.code, 1, "{outcome:?}");
    assert!(outcome.stderr.contains("timed out"), "{}", outcome.stderr);

    let pid = std::fs::read_to_string(&pidfile)
        .expect("the agent wrote its pid")
        .trim()
        .to_string();
    let status = std::process::Command::new("kill")
        .args(["-0", &pid])
        .stderr(std::process::Stdio::null())
        .status()
        .expect("kill -0 should run");
    assert!(
        !status.success(),
        "the agent process {pid} must not survive the timeout"
    );
}

// --- pmp agents setup -------------------------------------------------------

/// A console with scripted answers. Prompts are recorded so the tests can
/// assert what the user was shown; `None` at the end means end of input.
struct Scripted {
    terminal: bool,
    answers: VecDeque<Option<String>>,
    prompts: Vec<String>,
}

impl Scripted {
    fn new(terminal: bool, answers: &[&str]) -> Self {
        Self {
            terminal,
            answers: answers
                .iter()
                .map(|answer| Some((*answer).to_string()))
                .collect(),
            prompts: Vec::new(),
        }
    }

    fn prompts(&self) -> String {
        self.prompts.join("")
    }
}

impl super::Console for Scripted {
    fn is_terminal(&self) -> bool {
        self.terminal
    }

    fn prompt(&mut self, prompt: &str) -> Result<Option<String>, String> {
        self.prompts.push(prompt.to_string());
        Ok(self.answers.pop_front().unwrap_or(None))
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn setup_sandbox() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let config_file = dir.path().join("pmp").join("config.toml");
    (dir, config_file)
}

fn blocking<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a test runtime")
        .block_on(future)
}

fn setup(config_file: &Path, args: &[&str], console: &mut Scripted) -> Outcome {
    blocking(setup_unverified(&config(""), config_file, args, console))
}

async fn setup_unverified<'a>(
    config: &'a Config,
    config_file: &'a Path,
    args: &[&str],
    console: &'a mut Scripted,
) -> Outcome {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    setup_with(
        config,
        config_file,
        &args,
        Some(OsStr::new("/nonexistent-pmp-path")),
        None,
        console,
    )
    .await
}

fn setup_with_config(
    config: &Config,
    config_file: &Path,
    args: &[&str],
    console: &mut Scripted,
) -> Outcome {
    blocking(setup_unverified(config, config_file, args, console))
}

fn read_or_empty(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn setup_without_a_terminal_requires_agent_and_yes() {
    let (_dir, config_file) = setup_sandbox();
    let mut console = Scripted::new(false, &[]);

    let no_agent = setup(&config_file, &[], &mut console);
    assert_eq!(no_agent.code, 1);
    assert!(no_agent.stderr.contains("--agent <id>"), "{no_agent:?}");

    let no_yes = setup(&config_file, &["--agent", "codex"], &mut console);
    assert_eq!(no_yes.code, 1);
    assert!(no_yes.stderr.contains("--yes"), "{no_yes:?}");
    assert!(!config_file.exists(), "nothing may be written");

    let dry_run = setup(
        &config_file,
        &["--agent", "codex", "--dry-run"],
        &mut console,
    );
    assert_eq!(dry_run.code, 0, "{dry_run:?}");
    assert!(!config_file.exists(), "a dry run must not write");
}

#[test]
fn setup_creates_a_catalog_profile_non_interactively() {
    let (_dir, config_file) = setup_sandbox();
    let mut console = Scripted::new(false, &[]);

    let outcome = setup(&config_file, &["--agent", "codex", "--yes"], &mut console);

    assert_eq!(outcome.code, 0, "{outcome:?}");
    let text = read_or_empty(&config_file);
    assert!(text.contains("[agents.codex]"), "{text}");
    assert!(text.contains("command = \"codex-acp\""), "{text}");
    assert!(
        outcome.stdout.contains("Created profile 'codex'"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome.stdout.contains("pmp agents test codex"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome.stdout.contains("npm install -g"),
        "a missing agent must show its install instructions:\n{}",
        outcome.stdout
    );
    assert_eq!(console.prompts(), "", "there is no terminal to ask");
}

#[test]
fn setup_is_idempotent_and_keeps_manual_edits() {
    let (_dir, config_file) = setup_sandbox();
    let mut console = Scripted::new(false, &[]);
    setup(&config_file, &["--agent", "codex", "--yes"], &mut console);

    let edited = format!("{}# added by hand\n", read_or_empty(&config_file));
    std::fs::write(&config_file, &edited).unwrap();

    let outcome = setup(&config_file, &["--agent", "codex", "--yes"], &mut console);

    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        outcome.stdout.contains("already configured"),
        "{}",
        outcome.stdout
    );
    assert_eq!(read_or_empty(&config_file), edited);
}

#[test]
fn setup_dry_run_shows_the_profile_and_writes_nothing() {
    let (_dir, config_file) = setup_sandbox();
    let mut console = Scripted::new(false, &[]);

    let outcome = setup(
        &config_file,
        &["--agent", "antigravity", "--dry-run"],
        &mut console,
    );

    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(!config_file.exists(), "a dry run must not create the file");
    assert!(
        outcome.stdout.contains("[agents.antigravity]")
            && outcome.stdout.contains("args = [\"acp\"]"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome.stdout.contains("dry run: nothing written"),
        "{}",
        outcome.stdout
    );
}

#[test]
fn setup_creates_a_custom_profile() {
    let (_dir, config_file) = setup_sandbox();
    let mut console = Scripted::new(false, &[]);

    let outcome = setup(
        &config_file,
        &[
            "--agent",
            "custom",
            "--name",
            "reviewer",
            "--command",
            "/usr/bin/reviewer",
            "--args",
            "[\"--acp\", \"--verbose\"]",
            "--yes",
        ],
        &mut console,
    );

    assert_eq!(outcome.code, 0, "{outcome:?}");
    let text = read_or_empty(&config_file);
    assert!(text.contains("[agents.reviewer]"), "{text}");
    assert!(text.contains("command = \"/usr/bin/reviewer\""), "{text}");
    assert!(text.contains("args = [\"--acp\", \"--verbose\"]"), "{text}");
}

#[test]
fn setup_validates_custom_options_before_writing() {
    let (_dir, config_file) = setup_sandbox();
    let mut console = Scripted::new(false, &[]);
    let cases: &[(&[&str], &str)] = &[
        (
            &["--agent", "custom", "--name", "x", "--yes"],
            "custom agents need --command",
        ),
        (
            &["--agent", "custom", "--command", "x", "--yes"],
            "custom agents need --name",
        ),
        (
            &[
                "--agent",
                "custom",
                "--name",
                "bad name",
                "--command",
                "x",
                "--yes",
            ],
            "not valid",
        ),
        (
            &[
                "--agent",
                "custom",
                "--name",
                "x",
                "--command",
                "x",
                "--args",
                "nope",
                "--yes",
            ],
            "TOML array",
        ),
        (
            &["--agent", "codex", "--command", "x", "--yes"],
            "only valid with --agent custom",
        ),
        (&["--agent", "nope", "--yes"], "supported agents"),
        (
            &["--agent", "codex", "--wat", "--yes"],
            "unknown setup option",
        ),
    ];
    for (args, message) in cases {
        let outcome = setup(&config_file, args, &mut console);
        assert_eq!(outcome.code, 1, "{args:?} should fail: {outcome:?}");
        assert!(
            outcome.stderr.contains(message),
            "{args:?}: expected {message:?} in {:?}",
            outcome.stderr
        );
        assert!(!config_file.exists(), "{args:?} must not write");
    }
}

#[test]
fn setup_help_lists_setup_and_test() {
    let (_dir, config_file) = setup_sandbox();
    let mut console = Scripted::new(false, &[]);

    for args in [&["--help"][..], &["help"][..]] {
        let outcome = setup(&config_file, args, &mut console);
        assert_eq!(outcome.code, 0);
        assert_eq!(outcome.stdout, HELP);
    }
    assert!(HELP.contains("setup"), "{HELP}");
    assert!(HELP.contains("test [PROFILE]"), "{HELP}");
    for flag in [
        "--agent",
        "--name",
        "--command",
        "--args",
        "--yes",
        "--dry-run",
    ] {
        assert!(
            HELP.contains(flag),
            "help must document the real `{flag}` flag:\n{HELP}"
        );
    }
}

#[test]
fn an_interactive_run_chooses_a_detected_agent_and_confirms() {
    let (_dir, config_file) = setup_sandbox();
    // Menu choice (Codex is the second entry), "configure anyway" because the
    // PATH is empty, the default profile name and the final confirmation.
    let mut console = Scripted::new(true, &["2", "y", "", "y"]);

    let outcome = setup(&config_file, &[], &mut console);

    assert_eq!(outcome.code, 0, "{outcome:?}");
    let prompts = console.prompts();
    assert!(prompts.contains("Available agents:"), "{prompts}");
    assert!(
        prompts.contains("Choose an agent (default -> 1): "),
        "the default is labelled: {prompts}"
    );
    assert!(prompts.contains("Codex"), "{prompts}");
    assert!(prompts.contains("Configure it anyway?"), "{prompts}");
    assert!(prompts.contains("Profile name [codex]"), "{prompts}");
    assert!(prompts.contains("Write it to"), "{prompts}");
    assert!(prompts.contains("[agents.codex]"), "the preview is shown");
    let text = read_or_empty(&config_file);
    assert!(text.contains("[agents.codex]"), "{text}");
    assert!(outcome.stdout.contains("Created profile 'codex'"));
}

#[test]
fn an_interactive_run_accepts_a_custom_agent() {
    let (_dir, config_file) = setup_sandbox();
    let mut console = Scripted::new(true, &["c", "mine", "my-agent", "[\"--acp\"]", "y"]);

    let outcome = setup(&config_file, &[], &mut console);

    assert_eq!(outcome.code, 0, "{outcome:?}");
    let text = read_or_empty(&config_file);
    assert!(text.contains("[agents.mine]"), "{text}");
    assert!(text.contains("command = \"my-agent\""), "{text}");
    assert!(text.contains("args = [\"--acp\"]"), "{text}");
    assert!(console.prompts().contains("Args (TOML array)"));
}

#[test]
fn an_interactive_run_can_decline_to_write() {
    let (_dir, config_file) = setup_sandbox();
    let mut console = Scripted::new(true, &["2", "y", "", "n"]);

    let outcome = setup(&config_file, &[], &mut console);

    assert_eq!(outcome.code, 0, "declining is not an error: {outcome:?}");
    assert!(!config_file.exists(), "nothing may be written");
    assert!(outcome.stdout.contains("Nothing was written"));
}

#[test]
fn an_interactive_run_can_stop_before_configuring_a_missing_agent() {
    let (_dir, config_file) = setup_sandbox();
    let mut console = Scripted::new(true, &["2", "n"]);

    let outcome = setup(&config_file, &[], &mut console);

    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(!config_file.exists());
    assert!(outcome.stdout.contains("nothing was written"));
}

#[test]
fn an_interactive_run_reprompts_after_an_invalid_name() {
    let (_dir, config_file) = setup_sandbox();
    let mut console = Scripted::new(true, &["2", "y", "bad name", "good-name", "y"]);

    let outcome = setup(&config_file, &[], &mut console);

    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        console.prompts().contains("not valid"),
        "{}",
        console.prompts()
    );
    let text = read_or_empty(&config_file);
    assert!(text.contains("[agents.good-name]"), "{text}");
}

#[test]
fn an_interactive_conflict_requires_confirmation_and_keeps_env() {
    let (dir, config_file) = setup_sandbox();
    write(
        &config_file,
        "[agents.codex]\ncommand = \"old-codex\"\n\
         env = { API_KEY = \"super-secret\" }\n",
    );
    let config = Config::from_sources(
        Some("[agents.codex]\ncommand = \"old-codex\"\nenv = { API_KEY = \"super-secret\" }\n"),
        None,
        |_| None,
    );
    // Menu choice, configure anyway, keep the name, overwrite, write.
    let mut console = Scripted::new(true, &["2", "y", "", "y", "y"]);

    let outcome = setup_with_config(&config, &config_file, &[], &mut console);

    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        console.prompts().contains("Overwrite command and args?"),
        "{}",
        console.prompts()
    );
    let text = read_or_empty(&config_file);
    assert!(text.contains("command = \"codex-acp\""), "{text}");
    assert!(text.contains("API_KEY = \"super-secret\""), "{text}");
    assert!(
        !outcome.stdout.contains("super-secret"),
        "the summary must not print credentials:\n{}",
        outcome.stdout
    );
    let _ = dir;
}

#[test]
fn an_interactive_conflict_can_be_kept_untouched() {
    let (dir, config_file) = setup_sandbox();
    let original = "[agents.codex]\ncommand = \"old-codex\"\n";
    write(&config_file, original);
    let config = Config::from_sources(Some(original), None, |_| None);
    // Menu choice, configure anyway, keep the name, decline the overwrite.
    let mut console = Scripted::new(true, &["2", "y", "", "n"]);

    let outcome = setup_with_config(&config, &config_file, &[], &mut console);

    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        outcome.stdout.contains("Nothing was written"),
        "{outcome:?}"
    );
    assert_eq!(read_or_empty(&config_file), original);
    let _ = dir;
}

#[test]
fn a_catalog_conflict_is_shown_by_a_dry_run_without_writing() {
    let (_dir, config_file) = setup_sandbox();
    let original = "[agents.codex]\ncommand = \"old-codex\"\n";
    write(&config_file, original);
    let mut console = Scripted::new(false, &[]);

    let outcome = setup(
        &config_file,
        &["--agent", "codex", "--dry-run"],
        &mut console,
    );

    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        outcome.stdout.contains("command = \"codex-acp\""),
        "{}",
        outcome.stdout
    );
    assert!(outcome.stdout.contains("Would write"));
    assert_eq!(read_or_empty(&config_file), original);
}

// --- setup + test integration (C15) ----------------------------------------

// Every caller below is Unix-only, so the helper is too: otherwise the Windows
// CI job fails the build on dead code.
#[cfg(unix)]
fn setup_verified(
    config: &Config,
    config_file: &Path,
    args: &[&str],
    console: &mut Scripted,
) -> Outcome {
    blocking(async {
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        setup_with(
            config,
            config_file,
            &args,
            Some(OsStr::new("/nonexistent-pmp-path")),
            Some(Duration::from_secs(5)),
            console,
        )
        .await
    })
}

#[cfg(unix)]
#[test]
fn setup_offers_and_runs_the_handshake_after_writing() {
    let (dir, config_file) = setup_sandbox();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let agent = script(&bin, "fake-acp", &fake_handshake(1));
    let config = config("");
    // Command, args (default), write confirmation and verify confirmation.
    let mut console = Scripted::new(true, &[&agent.display().to_string(), "", "y", "y"]);

    let outcome = setup_verified(
        &config,
        &config_file,
        &["--agent", "custom", "--name", "fake"],
        &mut console,
    );

    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        console.prompts().contains("Verify it now"),
        "{}",
        console.prompts()
    );
    assert!(
        outcome
            .stdout
            .contains("ACP check: ok - fake 1.2.3 (ACP v1)"),
        "{}",
        outcome.stdout
    );
    assert!(outcome.stdout.contains("Summary:"), "{}", outcome.stdout);
    assert!(
        outcome.stdout.contains("profile: fake"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome.stdout.contains("press 'i' on a task"),
        "{}",
        outcome.stdout
    );
}

#[cfg(unix)]
#[test]
fn setup_verifies_automatically_with_yes() {
    let (dir, config_file) = setup_sandbox();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let agent = script(&bin, "fake-acp", &fake_handshake(1));
    let config = config("");
    let mut console = Scripted::new(false, &[]);

    let outcome = setup_verified(
        &config,
        &config_file,
        &[
            "--agent",
            "custom",
            "--name",
            "fake",
            "--command",
            &agent.display().to_string(),
            "--args",
            "[]",
            "--yes",
        ],
        &mut console,
    );

    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        outcome.stdout.contains("ACP check: ok"),
        "{}",
        outcome.stdout
    );
    assert_eq!(console.prompts(), "");
}

#[cfg(unix)]
#[test]
fn a_failed_handshake_keeps_the_saved_profile() {
    let (_dir, config_file) = setup_sandbox();
    let config = config("");
    let mut console = Scripted::new(false, &[]);

    let outcome = setup_verified(
        &config,
        &config_file,
        &[
            "--agent",
            "custom",
            "--name",
            "broken",
            "--command",
            "/bin/false",
            "--args",
            "[]",
            "--yes",
        ],
        &mut console,
    );

    assert_eq!(outcome.code, 0, "the write succeeds: {outcome:?}");
    assert!(
        outcome.stdout.contains("ACP check: failed"),
        "{}",
        outcome.stdout
    );
    assert!(
        outcome.stdout.contains("The profile was saved"),
        "{}",
        outcome.stdout
    );
    let text = read_or_empty(&config_file);
    assert!(text.contains("[agents.broken]"), "{text}");
    assert!(text.contains("command = \"/bin/false\""), "{text}");
}

#[cfg(unix)]
#[test]
fn an_interactive_run_can_skip_the_handshake() {
    let (dir, config_file) = setup_sandbox();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let agent = script(&bin, "fake-acp", &fake_handshake(1));
    let config = config("");
    // Command, args, write and decline the verification.
    let mut console = Scripted::new(true, &[&agent.display().to_string(), "", "y", "n"]);

    let outcome = setup_verified(
        &config,
        &config_file,
        &["--agent", "custom", "--name", "fake"],
        &mut console,
    );

    assert_eq!(outcome.code, 0, "{outcome:?}");
    assert!(
        outcome.stdout.contains("ACP check: not run"),
        "{}",
        outcome.stdout
    );
    assert!(read_or_empty(&config_file).contains("[agents.fake]"));
}
