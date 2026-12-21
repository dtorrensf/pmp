// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end tests for `pmp task run`: the real binary, the real SQLite store
//! and a scripted ACP agent that speaks the wire protocol over stdio.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pmp::db::repository::{
    NoteRepository, ProjectRepository, RepositoryPolicy, RunRepository, TaskRepository,
};
use pmp::db::sqlite::SqliteRepository;
use pmp::domain::agent_run::{AgentRunStatus, CleanupState};
use pmp::domain::task::{Priority, Status};
use serde_json::{Value, json};

const FAKE_AGENT: &str = r#"#!/usr/bin/env python3
import json
import os
import signal
import sys
import time

MODE = sys.argv[1] if len(sys.argv) > 1 else "ok"
CAPTURE = os.environ.get("CAPTURE", "")
PID_FILE = os.environ.get("PID_FILE", "")

def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()

def raw(text):
    sys.stdout.write(text + "\n")
    sys.stdout.flush()

def result(request_id, value):
    send({"jsonrpc": "2.0", "id": request_id, "result": value})

def error(request_id, message):
    send({"jsonrpc": "2.0", "id": request_id, "error": {"code": -32603, "message": message}})

def update(text):
    send({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "fake-session",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text},
            },
        },
    })

def wait_for_cancel():
    for line in sys.stdin:
        if not line.strip():
            continue
        message = json.loads(line)
        if message.get("method") == "session/cancel":
            open(CAPTURE + ".cancel", "w").write("cancelled")
            return True
    return False

for line in sys.stdin:
    if not line.strip():
        continue
    message = json.loads(line)
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        if MODE == "init_error":
            error(request_id, "login required")
            continue
        if MODE == "garbage_init":
            raw("this is not an ACP message")
            continue
        result(request_id, {
            "protocolVersion": 1,
            "agentInfo": {"name": "fake", "version": "1.0"},
            "agentCapabilities": {},
            "authMethods": [],
        })
    elif method == "session/new":
        open(CAPTURE + ".session", "w").write(json.dumps(message.get("params", {})))
        answer = {"sessionId": "fake-session"}
        if MODE == "models":
            answer["configOptions"] = [{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "sonnet",
                "options": [
                    {"value": "sonnet", "name": "Sonnet"},
                    {"value": "opus", "name": "Opus", "description": "Most capable"},
                ],
            }]
        result(request_id, answer)
    elif method == "session/set_config_option":
        open(CAPTURE + ".model", "w").write(json.dumps(message.get("params", {})))
        value = message.get("params", {}).get("value", "sonnet")
        result(request_id, {"configOptions": [{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": value,
            "options": [
                {"value": "sonnet", "name": "Sonnet"},
                {"value": "opus", "name": "Opus", "description": "Most capable"},
            ],
        }]})
    elif method == "session/prompt":
        open(CAPTURE + ".prompt", "w").write(json.dumps(message.get("params", {})))
        if MODE == "garbage_prompt":
            raw("{not json")
            continue
        if MODE == "crash_prompt":
            if PID_FILE:
                open(PID_FILE, "w").write(str(os.getpid()))
            os.kill(os.getpid(), signal.SIGKILL)
        if MODE == "exit_prompt":
            if PID_FILE:
                open(PID_FILE, "w").write(str(os.getpid()))
            sys.exit(7)
        if MODE == "commit":
            # Work inside the worktree the agent was started in, and commit it.
            import subprocess
            open("agent-change.txt", "w").write("agent work\n")
            subprocess.run(["git", "add", "agent-change.txt"], check=True)
            subprocess.run(["git", "commit", "-q", "-m", "agent work"], check=True)
            update("Committed the change.")
            result(request_id, {"stopReason": "end_turn"})
            continue
        if MODE == "cancel":
            update("working before the cancel")
            if wait_for_cancel():
                result(request_id, {"stopReason": "cancelled"})
            continue
        if MODE == "permission":
            send({
                "jsonrpc": "2.0",
                "id": "perm-1",
                "method": "session/request_permission",
                "params": {
                    "sessionId": "fake-session",
                    "toolCall": {
                        "toolCallId": "call-1",
                        "title": "Edit a file",
                        "kind": "edit",
                        "status": "pending",
                    },
                    "options": [
                        {"optionId": "allow", "name": "Allow once", "kind": "allow_once"},
                        {"optionId": "deny", "name": "Deny", "kind": "reject_once"},
                    ],
                },
            })
            for response in sys.stdin:
                if not response.strip():
                    continue
                answer = json.loads(response)
                if answer.get("id") == "perm-1":
                    open(CAPTURE + ".permission", "w").write(json.dumps(answer))
                    break
            update("permission answered")
            result(request_id, {"stopReason": "end_turn"})
            continue
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "fake-session",
                "update": {
                    "sessionUpdate": "plan",
                    "entries": [
                        {"content": "Inspect the task", "priority": "high", "status": "pending"},
                    ],
                },
            },
        })
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "fake-session",
                "update": {
                    "sessionUpdate": "tool_call",
                    "toolCallId": "call-1",
                    "title": "Read the task",
                    "kind": "read",
                    "status": "in_progress",
                },
            },
        })
        update("Implemented the task.")
        result(request_id, {"stopReason": "end_turn"})
    elif request_id is not None:
        error(request_id, "method not found")
"#;

struct Sandbox {
    _temp: tempfile::TempDir,
    /// The project checkout the runs branch from.
    workspace: PathBuf,
    data_home: PathBuf,
    config_home: PathBuf,
    capture: PathBuf,
    pid_file: PathBuf,
    repo: Arc<SqliteRepository>,
    project_id: i64,
    version_id: i64,
    task_id: i64,
}

fn write_agent(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join("fake-agent.py");
    std::fs::write(&path, FAKE_AGENT).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// Runs git in `dir` with a fixed identity; panics when git fails.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=PMP Test",
            "-c",
            "user.email=pmp@example.test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("git should run");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A Git checkout with one commit, the precondition of every agent run.
fn init_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("README.md"), "initial\n").unwrap();
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "-q", "-m", "initial"]);
}

fn sandbox() -> Sandbox {
    sandbox_with_mode("ok")
}

fn sandbox_with_mode(mode: &str) -> Sandbox {
    let temp = tempfile::tempdir().unwrap();
    let data_home = temp.path().join("data");
    let data_dir = data_home.join("pmp");
    let config_home = temp.path().join("config");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(config_home.join("pmp")).unwrap();
    init_repo(&workspace);

    let repo = Arc::new(SqliteRepository::open(data_dir.join("pmp.db")).unwrap());
    let project = repo
        .create_project("Alpha", "", Some(workspace.to_string_lossy().as_ref()))
        .unwrap();
    let project_id = project.id.unwrap();
    let version_id = repo.default_version_id(project_id).unwrap();
    let task_id = repo
        .create_task(
            project_id,
            version_id,
            "C8 integration",
            "",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();

    let agent = write_agent(temp.path());
    let capture = temp.path().join("capture");
    let pid_file = temp.path().join("agent.pid");
    write_config(
        &config_home,
        &agent,
        mode,
        &capture,
        &pid_file,
        &BTreeMap::new(),
    );

    Sandbox {
        _temp: temp,
        workspace,
        data_home,
        config_home,
        capture,
        pid_file,
        repo,
        project_id,
        version_id,
        task_id,
    }
}

fn write_config(
    config_home: &Path,
    agent: &Path,
    mode: &str,
    capture: &Path,
    pid_file: &Path,
    extra_env: &BTreeMap<String, String>,
) {
    let mut env = BTreeMap::from([
        ("CAPTURE".to_string(), capture.display().to_string()),
        ("PID_FILE".to_string(), pid_file.display().to_string()),
    ]);
    env.extend(extra_env.clone());
    let env = env
        .iter()
        .map(|(key, value)| {
            format!(
                "{key} = {}",
                serde_json::to_string(value).expect("a TOML string")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text = format!(
        "[agents.fake]\ncommand = {}\nargs = [{}]\n\n[agents.fake.env]\n{}\n",
        serde_json::to_string(&agent.display().to_string()).unwrap(),
        serde_json::to_string(mode).unwrap(),
        env
    );
    std::fs::write(config_home.join("pmp/config.toml"), text).unwrap();
}

impl Sandbox {
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_pmp"));
        command
            .env("PMP_DATA_DIR", self.data_home.join("pmp"))
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("NO_COLOR", "1")
            .env("PMP_ASCII", "1")
            .env("GIT_AUTHOR_NAME", "PMP Test")
            .env("GIT_AUTHOR_EMAIL", "pmp@example.test")
            .env("GIT_COMMITTER_NAME", "PMP Test")
            .env("GIT_COMMITTER_EMAIL", "pmp@example.test");
        command
    }

    fn run(&self, extra: &[&str]) -> std::process::Output {
        self.command()
            .arg("task")
            .arg("run")
            .arg(self.task_id.to_string())
            .arg("--agent")
            .arg("fake")
            .args(extra)
            .output()
            .expect("pmp task run should spawn")
    }

    /// Runs `pmp task <args>` with the sandbox store and configuration.
    fn task(&self, args: &[&str]) -> std::process::Output {
        self.command()
            .arg("task")
            .args(args)
            .output()
            .expect("pmp task should spawn")
    }

    fn json_lines(&self, output: &std::process::Output) -> Vec<Value> {
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                serde_json::from_str(line)
                    .unwrap_or_else(|error| panic!("stdout is not JSON lines: {line:?}: {error}"))
            })
            .collect()
    }

    fn capture_path(&self, extension: &str) -> PathBuf {
        self.capture.with_extension(extension)
    }

    fn capture(&self, extension: &str) -> Value {
        let path = self.capture.with_extension(extension);
        serde_json::from_str(
            &std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("missing {}: {error}", path.display())),
        )
        .unwrap()
    }

    fn wait_for_capture(&self, extension: &str) {
        let path = self.capture.with_extension(extension);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.exists() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {}",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn python_available() -> bool {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not available");
        return false;
    }
    true
}

#[test]
fn task_run_applies_and_records_the_model_override() {
    if !python_available() {
        return;
    }
    let sandbox = sandbox_with_mode("models");
    let output = sandbox.run(&["--json", "--model", "opus"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}\n{output:?}");

    let events = sandbox.json_lines(&output);
    let start = events
        .iter()
        .find(|event| event["event"] == "start")
        .expect("a start event");
    assert_eq!(start["model"], "opus");

    let sent = sandbox.capture("model");
    assert_eq!(sent["sessionId"], "fake-session");
    assert_eq!(sent["configId"], "model");
    assert_eq!(sent["value"], "opus");

    let runs = sandbox.repo.list_agent_runs(sandbox.task_id).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].model.as_deref(), Some("opus"));
    assert_eq!(runs[0].status, AgentRunStatus::Finished);
}

#[test]
fn a_headless_run_without_a_model_keeps_and_records_the_agent_default() {
    if !python_available() {
        return;
    }
    let sandbox = sandbox_with_mode("models");
    let output = sandbox.run(&["--json"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}\n{output:?}");

    let events = sandbox.json_lines(&output);
    let start = events
        .iter()
        .find(|event| event["event"] == "start")
        .expect("a start event");
    assert_eq!(start["model"], "sonnet");
    assert!(
        !sandbox.capture_path("model").exists(),
        "the agent default must not be sent as an override"
    );

    let runs = sandbox.repo.list_agent_runs(sandbox.task_id).unwrap();
    assert_eq!(runs[0].model.as_deref(), Some("sonnet"));
    assert_eq!(runs[0].status, AgentRunStatus::Finished);
}

#[test]
fn an_unavailable_model_fails_before_the_prompt() {
    if !python_available() {
        return;
    }
    let sandbox = sandbox_with_mode("models");
    let output = sandbox.run(&["--model", "gpt"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("not available"), "{stderr}");
    assert!(stderr.contains("sonnet, opus"), "{stderr}");
    assert!(
        !sandbox.capture_path("prompt").exists(),
        "the prompt must not be sent"
    );
    let runs = sandbox.repo.list_agent_runs(sandbox.task_id).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, AgentRunStatus::Failed);
    assert!(runs[0].model.is_none());
}

#[test]
fn task_run_streams_json_and_persists_the_run() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let sandbox = sandbox();
    let output = sandbox.run(&["--json"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}\n{output:?}");
    let events = sandbox.json_lines(&output);
    let start = events
        .iter()
        .find(|event| event["event"] == "start")
        .expect("a start event");
    assert_eq!(start["task_id"], sandbox.task_id);
    assert_eq!(start["project_id"], sandbox.project_id);
    assert_eq!(start["version_id"], sandbox.version_id);
    assert_eq!(start["agent"], "fake");
    assert_eq!(start["session"], "fake-session");
    assert!(
        events
            .iter()
            .any(|event| event["event"] == "update" && event["text"] == "Implemented the task."),
        "streamed text is reported: {events:?}"
    );
    assert!(
        events.iter().any(|event| event["event"] == "plan"),
        "the plan is reported: {events:?}"
    );
    assert!(
        events.iter().any(|event| event["event"] == "tool"),
        "tool calls are reported: {events:?}"
    );
    let finish = events
        .iter()
        .find(|event| event["event"] == "finish")
        .expect("a finish event");
    assert_eq!(finish["status"], "finished");
    assert_eq!(finish["stop_reason"], "end_turn");
    assert!(finish["run_id"].as_i64().unwrap() > 0);

    let session = sandbox.capture("session");
    let server = &session["mcpServers"][0];
    assert_eq!(server["name"], "pmp");
    assert_eq!(server["command"], env!("CARGO_BIN_EXE_pmp"));
    assert_eq!(
        server["args"],
        json!([
            "mcp",
            "--project",
            sandbox.project_id.to_string(),
            "--run-id",
            finish["run_id"].as_i64().unwrap().to_string(),
            "--task-id",
            sandbox.task_id.to_string()
        ])
    );
    assert_eq!(server["env"][0]["name"], "PMP_DATA_DIR");
    assert_eq!(
        server["env"][0]["value"],
        sandbox.data_home.join("pmp").to_string_lossy().as_ref()
    );

    let prompt = sandbox.capture("prompt");
    let text = prompt["prompt"][0]["text"].as_str().unwrap();
    assert!(text.contains(&format!("`project_id`: {}", sandbox.project_id)));
    assert!(text.contains(&format!("`task_id`: {}", sandbox.task_id)));

    let runs = sandbox.repo.list_agent_runs(sandbox.task_id).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, AgentRunStatus::Finished);
    assert_eq!(runs[0].agent_profile, "fake");
    assert_eq!(runs[0].session_id, "fake-session");
    assert_eq!(runs[0].stop_reason.as_deref(), Some("end_turn"));
    let transcript_path = runs[0].transcript_path.as_deref().unwrap();
    let transcript = std::fs::read_to_string(transcript_path).unwrap();
    assert!(transcript.contains("agent_message_chunk"), "{transcript}");
    assert!(transcript.contains("Implemented the task."), "{transcript}");

    // The run works in its own worktree and keeps it for review.
    let workspace = runs[0]
        .workspace
        .as_ref()
        .expect("the run records its worktree");
    assert_eq!(workspace.state, CleanupState::Retained);
    assert_eq!(session["cwd"], workspace.path.as_str());
    assert_eq!(start["workspace"]["path"], workspace.path.as_str());
    assert_eq!(start["run_id"], runs[0].id.unwrap());
    assert!(Path::new(&workspace.path).join("README.md").is_file());
    assert!(
        workspace
            .branch
            .starts_with(&format!("pmp/task-{}-run-", sandbox.task_id)),
        "{workspace:?}"
    );
    assert_eq!(
        git(&sandbox.workspace, &["rev-parse", "HEAD"]),
        workspace.base_commit
    );
    // The checkout and the project's working_dir are untouched.
    assert_eq!(git(&sandbox.workspace, &["status", "--porcelain"]), "");
    let project = sandbox.repo.get_project(sandbox.project_id).unwrap();
    assert_eq!(
        project.working_dir.as_deref(),
        Some(sandbox.workspace.to_string_lossy().as_ref())
    );

    let notes = sandbox.repo.list_task_notes(sandbox.task_id).unwrap();
    assert!(
        notes.iter().any(|note| note
            .content
            .contains("Agent run finished with fake (end_turn).")),
        "{notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|note| note.content.contains("Implemented the task.")),
        "{notes:?}"
    );
    assert_eq!(
        sandbox.repo.get_task(sandbox.task_id).unwrap().status,
        Status::InReview,
        "a successful headless turn moves the task to in_review for the user"
    );
}

#[test]
fn task_run_text_mode_names_the_agent_and_the_outcome() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let sandbox = sandbox();
    let output = sandbox.run(&[]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}\n{output:?}");
    assert!(stdout.contains("pmp task run: task #"), "{stdout}");
    assert!(stdout.contains("Implemented the task."), "{stdout}");
    assert!(
        stdout.contains("Agent run finished with fake (end_turn)."),
        "{stdout}"
    );
    assert!(stdout.contains("run #"), "{stdout}");
    assert!(
        !stdout
            .lines()
            .any(|line| line.trim_start().starts_with('{')),
        "text mode does not emit JSON: {stdout}"
    );
}

#[test]
fn task_help_does_not_open_the_store_and_usage_errors_exit_two() {
    let sandbox = sandbox();
    let help = sandbox.command().args(["task", "--help"]).output().unwrap();
    assert!(help.status.success(), "{help:?}");
    assert!(String::from_utf8_lossy(&help.stdout).contains("pmp task run <task_id>"));

    let usage = sandbox.command().args(["task", "run"]).output().unwrap();
    assert_eq!(usage.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&usage.stderr).contains("missing task id"));

    let unknown = sandbox
        .command()
        .args(["task", "run", "1", "--agent", "missing"])
        .output()
        .unwrap();
    assert_eq!(unknown.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&unknown.stderr).contains("unknown agent profile"),
        "{unknown:?}"
    );
}

#[test]
fn task_run_denies_permissions_unless_explicitly_allowed() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let denied_sandbox = sandbox();
    write_config(
        &denied_sandbox.config_home,
        &denied_sandbox._temp.path().join("fake-agent.py"),
        "permission",
        &denied_sandbox.capture,
        &denied_sandbox.pid_file,
        &BTreeMap::new(),
    );
    let denied = denied_sandbox.run(&["--json"]);
    assert!(denied.status.success(), "{denied:?}");
    let answer = denied_sandbox.capture("permission");
    assert_eq!(answer["result"]["outcome"]["outcome"], "selected");
    assert_eq!(answer["result"]["outcome"]["optionId"], "deny", "{answer}");

    let allowed_sandbox = sandbox();
    write_config(
        &allowed_sandbox.config_home,
        &allowed_sandbox._temp.path().join("fake-agent.py"),
        "permission",
        &allowed_sandbox.capture,
        &allowed_sandbox.pid_file,
        &BTreeMap::new(),
    );
    let allowed = allowed_sandbox.run(&["--json", "--allow-permissions"]);
    assert!(allowed.status.success(), "{allowed:?}");
    let answer = allowed_sandbox.capture("permission");
    assert_eq!(answer["result"]["outcome"]["outcome"], "selected");
    assert_eq!(answer["result"]["outcome"]["optionId"], "allow", "{answer}");
}

#[test]
fn task_run_recovers_from_a_crash_and_records_a_failed_run() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let sandbox = sandbox();
    write_config(
        &sandbox.config_home,
        &sandbox._temp.path().join("fake-agent.py"),
        "crash_prompt",
        &sandbox.capture,
        &sandbox.pid_file,
        &BTreeMap::new(),
    );
    let output = sandbox.run(&["--json"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let events = sandbox.json_lines(&output);
    let finish = events
        .iter()
        .find(|event| event["event"] == "finish")
        .expect("a finish event");
    assert_eq!(finish["status"], "failed");
    assert!(
        finish["summary"]
            .as_str()
            .unwrap()
            .contains("Agent run failed with fake"),
        "{finish}"
    );
    let pid = std::fs::read_to_string(&sandbox.pid_file).unwrap();
    let alive = Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!alive.success(), "the crashed child is gone");

    let runs = sandbox.repo.list_agent_runs(sandbox.task_id).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, AgentRunStatus::Failed);
    assert!(runs[0].summary.as_deref().unwrap().contains("failed"));
    assert!(
        sandbox
            .repo
            .list_task_notes(sandbox.task_id)
            .unwrap()
            .iter()
            .any(|note| note.content.contains("Agent run failed with fake")),
        "the failure is noted"
    );
    assert_eq!(
        sandbox.repo.get_task(sandbox.task_id).unwrap().status,
        Status::InProgress,
        "a failed run never marks the task done"
    );
}

#[test]
fn task_run_cancels_on_sigint_and_records_a_cancelled_run() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let sandbox = sandbox();
    write_config(
        &sandbox.config_home,
        &sandbox._temp.path().join("fake-agent.py"),
        "cancel",
        &sandbox.capture,
        &sandbox.pid_file,
        &BTreeMap::new(),
    );
    let child = sandbox
        .command()
        .args([
            "task",
            "run",
            &sandbox.task_id.to_string(),
            "--agent",
            "fake",
            "--json",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("pmp task run should spawn");
    sandbox.wait_for_capture("prompt");
    let status = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success(), "SIGINT was delivered");
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(
        sandbox.capture.with_extension("cancel").exists(),
        "the agent received session/cancel"
    );
    let runs = sandbox.repo.list_agent_runs(sandbox.task_id).unwrap();
    assert_eq!(runs[0].status, AgentRunStatus::Cancelled);
    assert!(runs[0].summary.as_deref().unwrap().contains("cancelled"));
    // A cancelled run keeps its worktree for review.
    let workspace = runs[0].workspace.as_ref().expect("a worktree was created");
    assert_eq!(workspace.state, CleanupState::Retained);
    assert!(Path::new(&workspace.path).is_dir());
    assert!(
        sandbox
            .repo
            .list_task_notes(sandbox.task_id)
            .unwrap()
            .iter()
            .any(|note| note.content.contains("cancelled")),
        "the cancellation is noted"
    );
    assert_eq!(
        sandbox.repo.get_task(sandbox.task_id).unwrap().status,
        Status::InProgress
    );
}

#[test]
fn task_run_missing_binary_records_a_failed_attempt() {
    let sandbox = sandbox();
    std::fs::write(
        sandbox.config_home.join("pmp/config.toml"),
        "[agents.fake]\ncommand = \"pmp-agent-that-does-not-exist\"\n",
    )
    .unwrap();
    let output = sandbox.run(&["--json"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let events = sandbox.json_lines(&output);
    assert_eq!(events[0]["event"], "error");
    assert_eq!(events[0]["code"], "agent_unavailable");
    let runs = sandbox.repo.list_agent_runs(sandbox.task_id).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, AgentRunStatus::Failed);
    assert_eq!(
        sandbox.repo.get_task(sandbox.task_id).unwrap().status,
        Status::Todo,
        "a launch that never started leaves the task untouched"
    );
    // Nothing was done in the worktree: it and its branch are released.
    let workspace = runs[0]
        .workspace
        .as_ref()
        .expect("the attempt had a worktree");
    assert_eq!(workspace.state, CleanupState::BranchRemoved);
    assert!(!Path::new(&workspace.path).exists());
    assert_eq!(
        git(&sandbox.workspace, &["branch", "--list", &workspace.branch]),
        ""
    );
    assert_eq!(git(&sandbox.workspace, &["status", "--porcelain"]), "");
}

#[test]
fn task_run_refuses_a_dirty_checkout_before_creating_anything() {
    let sandbox = sandbox();
    std::fs::write(sandbox.workspace.join("notes.txt"), "not committed\n").unwrap();
    let output = sandbox.run(&[]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("uncommitted change"), "{stderr}");
    assert!(stderr.contains("notes.txt"), "{stderr}");
    assert!(
        sandbox
            .repo
            .list_agent_runs(sandbox.task_id)
            .unwrap()
            .is_empty()
    );
    assert!(
        !sandbox.capture.with_extension("session").exists(),
        "no agent was launched"
    );
    assert!(
        !sandbox.data_home.join("pmp/worktrees").exists(),
        "no worktree directory was created"
    );
}

#[test]
fn task_run_refuses_a_project_directory_that_is_not_git() {
    let sandbox = sandbox();
    let plain = sandbox._temp.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    sandbox
        .repo
        .update_project(
            sandbox.project_id,
            "Alpha",
            "",
            Some(plain.to_string_lossy().as_ref()),
        )
        .unwrap();
    let output = sandbox.run(&["--json"]);
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let events = sandbox.json_lines(&output);
    assert_eq!(events[0]["event"], "error");
    assert_eq!(events[0]["code"], "validation");
    assert!(
        events[0]["message"]
            .as_str()
            .unwrap()
            .contains("not a Git repository"),
        "{events:?}"
    );
    assert!(
        sandbox
            .repo
            .list_agent_runs(sandbox.task_id)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn task_run_keeps_the_agent_commits_and_cleans_up_only_with_confirmation() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let sandbox = sandbox();
    let agent = sandbox._temp.path().join("fake-agent.py");
    write_config(
        &sandbox.config_home,
        &agent,
        "commit",
        &sandbox.capture,
        &sandbox.pid_file,
        &BTreeMap::new(),
    );
    let head = git(&sandbox.workspace, &["rev-parse", "HEAD"]);

    let output = sandbox.run(&[]);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("workspace:"), "{stdout}");
    assert!(stdout.contains("pmp task cleanup"), "{stdout}");

    let run = sandbox
        .repo
        .list_agent_runs(sandbox.task_id)
        .unwrap()
        .remove(0);
    let run_id = run.id.unwrap();
    let workspace = run.workspace.clone().expect("the run has a worktree");
    assert_eq!(workspace.base_commit, head);
    assert_eq!(
        git(
            &sandbox.workspace,
            &[
                "rev-list",
                "--count",
                &format!("{head}..{}", workspace.branch)
            ]
        ),
        "1",
        "the agent's commit is on the run branch"
    );
    assert!(!sandbox.workspace.join("agent-change.txt").exists());
    assert_eq!(git(&sandbox.workspace, &["rev-parse", "HEAD"]), head);

    // `runs` lists the run with its worktree.
    let listing = sandbox.task(&["runs", &sandbox.task_id.to_string()]);
    assert!(listing.status.success(), "{listing:?}");
    let text = String::from_utf8_lossy(&listing.stdout);
    assert!(text.contains(&format!("run #{run_id} finished")), "{text}");
    assert!(text.contains(&workspace.branch), "{text}");

    // Removing the worktree keeps the branch with the agent's commit.
    let cleaned = sandbox.task(&["cleanup", &run_id.to_string()]);
    assert_eq!(cleaned.status.code(), Some(0), "{cleaned:?}");
    assert!(!Path::new(&workspace.path).exists());
    assert_ne!(
        git(&sandbox.workspace, &["branch", "--list", &workspace.branch]),
        ""
    );

    // Deleting the branch would lose the commit: it needs the explicit flag.
    let refused = sandbox.task(&["cleanup", &run_id.to_string(), "--delete-branch"]);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("not merged"),
        "{refused:?}"
    );
    assert_ne!(
        git(&sandbox.workspace, &["branch", "--list", &workspace.branch]),
        ""
    );

    let deleted = sandbox.task(&[
        "cleanup",
        &run_id.to_string(),
        "--delete-branch",
        "--discard-commits",
    ]);
    assert_eq!(deleted.status.code(), Some(0), "{deleted:?}");
    assert_eq!(
        git(&sandbox.workspace, &["branch", "--list", &workspace.branch]),
        ""
    );
    let run = sandbox.repo.get_agent_run(run_id).unwrap();
    assert_eq!(run.workspace.unwrap().state, CleanupState::BranchRemoved);
    assert_eq!(git(&sandbox.workspace, &["status", "--porcelain"]), "");
}

#[test]
fn task_cleanup_refuses_uncommitted_changes_until_discarded() {
    let sandbox = sandbox();
    let output = sandbox.run(&[]);
    assert!(output.status.success(), "{output:?}");
    let run = sandbox
        .repo
        .list_agent_runs(sandbox.task_id)
        .unwrap()
        .remove(0);
    let run_id = run.id.unwrap();
    let workspace = run.workspace.unwrap();
    std::fs::write(Path::new(&workspace.path).join("draft.txt"), "wip\n").unwrap();

    let refused = sandbox.task(&["cleanup", &run_id.to_string(), "--json"]);
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    let events = sandbox.json_lines(&refused);
    assert_eq!(events[0]["code"], "confirmation_required");
    assert!(Path::new(&workspace.path).join("draft.txt").exists());

    let discarded = sandbox.task(&["cleanup", &run_id.to_string(), "--discard-changes"]);
    assert_eq!(discarded.status.code(), Some(0), "{discarded:?}");
    assert!(!Path::new(&workspace.path).exists());
    // Same request again: nothing left to do, nothing fails.
    let again = sandbox.task(&["cleanup", &run_id.to_string(), "--discard-changes"]);
    assert_eq!(again.status.code(), Some(0), "{again:?}");
}

#[test]
fn task_run_failed_initialize_is_reported_and_recorded() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let sandbox = sandbox();
    write_config(
        &sandbox.config_home,
        &sandbox._temp.path().join("fake-agent.py"),
        "init_error",
        &sandbox.capture,
        &sandbox.pid_file,
        &BTreeMap::new(),
    );
    let output = sandbox.run(&["--json"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let events = sandbox.json_lines(&output);
    assert_eq!(events[0]["event"], "error");
    assert!(
        events[0]["message"]
            .as_str()
            .unwrap()
            .contains("login required"),
        "{events:?}"
    );
    let runs = sandbox.repo.list_agent_runs(sandbox.task_id).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, AgentRunStatus::Failed);
    assert_eq!(
        sandbox.repo.get_task(sandbox.task_id).unwrap().status,
        Status::Todo,
        "a handshake that never sent a prompt leaves the task untouched"
    );
}

#[test]
fn task_run_garbage_on_prompt_fails_without_corrupting_the_task() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let sandbox = sandbox();
    write_config(
        &sandbox.config_home,
        &sandbox._temp.path().join("fake-agent.py"),
        "garbage_prompt",
        &sandbox.capture,
        &sandbox.pid_file,
        &BTreeMap::new(),
    );
    let output = sandbox.run(&["--json"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let events = sandbox.json_lines(&output);
    let finish = events
        .iter()
        .find(|event| event["event"] == "finish")
        .expect("a finish event");
    assert_eq!(finish["status"], "failed");
    let runs = sandbox.repo.list_agent_runs(sandbox.task_id).unwrap();
    assert_eq!(runs[0].status, AgentRunStatus::Failed);
    assert!(
        runs[0].summary.as_deref().unwrap().contains("invalid JSON"),
        "{runs:?}"
    );
    assert_eq!(
        sandbox.repo.get_task(sandbox.task_id).unwrap().status,
        Status::InProgress
    );
    assert_eq!(
        sandbox.repo.list_task_notes(sandbox.task_id).unwrap().len(),
        1
    );
}

#[test]
fn task_run_exit_nonzero_mid_prompt_is_a_failed_run() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not available");
        return;
    }
    let sandbox = sandbox();
    write_config(
        &sandbox.config_home,
        &sandbox._temp.path().join("fake-agent.py"),
        "exit_prompt",
        &sandbox.capture,
        &sandbox.pid_file,
        &BTreeMap::new(),
    );
    let output = sandbox.run(&["--json"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let runs = sandbox.repo.list_agent_runs(sandbox.task_id).unwrap();
    assert_eq!(runs[0].status, AgentRunStatus::Failed);
    assert!(
        runs[0].summary.as_deref().unwrap().contains("connection"),
        "{runs:?}"
    );
}
