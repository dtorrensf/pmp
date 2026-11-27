// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for `pmp agents test`: the handshake against the simulated agent, the
//! process lifecycle and the exit codes, with no dependency on installed
//! agents.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tempfile::TempDir;

use super::{HELP, check_connected, run_with, sanitize, strip_ansi};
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
