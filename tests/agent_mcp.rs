// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! End-to-end check of C5: an ACP agent receives a `pmp` MCP server scoped to
//! the task's project, invokes it over stdio, and the TUI's shared SQLite store
//! shows the notes and status the agent wrote.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use pmp::app::App;
use pmp::config::AgentProfile;
use pmp::db::repository::{NoteRepository, ProjectRepository, RepositoryPolicy, TaskRepository};
use pmp::db::sqlite::SqliteRepository;
use pmp::domain::task::{Priority, Status};
use pmp::screens::Action;
use pmp::tui::events::TuiEvent;
use pmp::tui::sessions::AgentSessions;
use serde_json::{Value, json};

const FAKE_AGENT: &str = r#"#!/usr/bin/env python3
import json
import os
import subprocess
import sys

CAPTURE = __CAPTURE__
TASK_ID = __TASK__
servers = []

def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()

def call_mcp(server):
    env = os.environ.copy()
    for variable in server.get("env", []):
        env[variable["name"]] = variable["value"]
    process = subprocess.Popen(
        [server["command"], *server.get("args", [])],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        env=env,
    )

    def rpc(request_id, method, params):
        process.stdin.write(json.dumps({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": method,
            "params": params,
        }) + "\n")
        process.stdin.flush()
        while True:
            line = process.stdout.readline()
            if not line:
                raise RuntimeError("MCP server closed")
            message = json.loads(line)
            if message.get("id") == request_id:
                return message

    initialized = rpc(1, "initialize", {
        "protocolVersion": "2024-11-05",
        "capabilities": {},
        "clientInfo": {"name": "fake-agent", "version": "1.0"},
    })
    process.stdin.write(json.dumps({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
    }) + "\n")
    process.stdin.flush()
    noted = rpc(2, "tools/call", {
        "name": "add_task_note",
        "arguments": {"task_id": TASK_ID, "content": "agent wrote through MCP"},
    })
    status = rpc(3, "tools/call", {
        "name": "update_task_status",
        "arguments": {"task_id": TASK_ID, "status": "done"},
    })
    process.stdin.close()
    try:
        process.wait(timeout=3)
    except Exception:
        process.kill()
    return {"initialized": initialized, "note": noted, "status": status}

for line in sys.stdin:
    if not line.strip():
        continue
    message = json.loads(line)
    method = message.get("method")
    request_id = message.get("id")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "protocolVersion": 1,
                "agentInfo": {"name": "fake", "version": "1.0"},
                "agentCapabilities": {},
                "authMethods": [],
            },
        })
    elif method == "session/new":
        servers = message.get("params", {}).get("mcpServers", [])
        open(CAPTURE + ".session", "w").write(json.dumps(message.get("params", {})))
        send({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {"sessionId": "fake-session"},
        })
    elif method == "session/prompt":
        open(CAPTURE + ".prompt", "w").write(json.dumps(message.get("params", {})))
        try:
            result = call_mcp(servers[0])
            open(CAPTURE + ".mcp", "w").write(json.dumps(result))
        except Exception as error:
            open(CAPTURE + ".mcp", "w").write(json.dumps({"error": str(error)}))
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "fake-session",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "MCP updated the task."},
                },
            },
        })
        send({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {"stopReason": "end_turn"},
        })
    elif method == "session/cancel":
        pass
    elif request_id is not None:
        send({
            "jsonrpc": "2.0",
            "id": request_id,
            "error": {"code": -32601, "message": "method not found"},
        })
"#;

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

fn write_agent(dir: &Path, task_id: i64, capture: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let script = FAKE_AGENT
        .replace(
            "__CAPTURE__",
            &serde_json::to_string(&capture.to_string_lossy()).unwrap(),
        )
        .replace("__TASK__", &task_id.to_string());
    let path = dir.join("fake-agent.py");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[tokio::test]
async fn an_acp_agent_uses_the_injected_scoped_pmp_mcp_server() {
    if Command::new("python3").arg("--version").output().is_err() {
        eprintln!("skipping: python3 is not available");
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let data_dir = temp.path().join("data").join("pmp");
    std::fs::create_dir_all(&data_dir).unwrap();
    let workspace = temp.path().join("workspace");
    init_repo(&workspace);
    let capture = temp.path().join("capture");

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
            "C5 integration",
            "",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();
    let prepared = pmp::application::runs::prepare(repo.as_ref(), task_id).unwrap();
    assert!(
        prepared
            .prompt
            .contains(&format!("`project_id`: {project_id}"))
    );
    assert!(
        prepared
            .prompt
            .contains(&format!("`version_id`: {version_id}"))
    );
    assert!(prepared.prompt.contains(&format!("`task_id`: {task_id}")));

    let agent = write_agent(temp.path(), task_id, &capture);
    let profile = AgentProfile {
        command: agent.to_string_lossy().into_owned(),
        args: Vec::new(),
        env: BTreeMap::new(),
        model: None,
    };
    let mut app = App::new(repo.clone());
    app.set_agent_profiles(BTreeMap::from([("fake".to_string(), profile.clone())]));
    app.dispatch(Action::ImplementTask { task_id });
    let request = app
        .take_agent_request()
        .expect("the app queues the validated run");

    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut sessions = AgentSessions::new(sender)
        .with_mcp_executable(PathBuf::from(env!("CARGO_BIN_EXE_pmp")))
        .with_mcp_data_dir(data_dir.clone())
        .with_worktrees_dir(temp.path().join("worktrees"));

    let started = sessions
        .start_task(&request.agent, &profile, &request.prepared, repo.clone())
        .await
        .expect("the simulated agent starts");
    let session = started.session.clone();
    app.agent_session_started(session.clone(), None);

    let finished = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match receiver.recv().await {
                Some(TuiEvent::AgentFinished(finished)) => break *finished,
                Some(_) => {}
                None => panic!("the event channel closed"),
            }
        }
    })
    .await
    .expect("the agent finishes the turn");
    app.finish_agent_turn(&finished);
    let closed = sessions
        .close(&session)
        .await
        .expect("the session is closed after its single turn");
    app.agent_session_closed(&closed);

    assert_eq!(finished.session, session);
    assert_eq!(finished.task_id, task_id);
    assert_eq!(finished.transcript, "MCP updated the task.");
    assert_eq!(finished.run_id, started.run_id);

    let session_params: Value =
        serde_json::from_str(&std::fs::read_to_string(capture.with_extension("session")).unwrap())
            .unwrap();
    // The agent runs in its isolated worktree, never in the project checkout.
    assert_eq!(
        session_params["cwd"],
        started.workspace.path.as_str(),
        "{session_params}"
    );
    assert_ne!(started.workspace.path, workspace.display().to_string());
    let server = &session_params["mcpServers"][0];
    assert_eq!(server["name"], "pmp");
    assert_eq!(server["command"], env!("CARGO_BIN_EXE_pmp"));
    assert_eq!(
        server["args"],
        json!([
            "mcp",
            "--project",
            project_id.to_string(),
            "--run-id",
            started.run_id.to_string(),
            "--task-id",
            task_id.to_string()
        ])
    );
    assert_eq!(server["env"][0]["name"], "XDG_DATA_HOME");
    assert_eq!(
        server["env"][0]["value"],
        data_dir.parent().unwrap().to_string_lossy().as_ref()
    );

    let prompt: Value =
        serde_json::from_str(&std::fs::read_to_string(capture.with_extension("prompt")).unwrap())
            .unwrap();
    let prompt_text = prompt["prompt"][0]["text"].as_str().unwrap();
    assert!(prompt_text.contains(&format!("`project_id`: {project_id}")));
    assert!(prompt_text.contains(&format!("`version_id`: {version_id}")));
    assert!(prompt_text.contains(&format!("`task_id`: {task_id}")));
    assert!(prompt_text.contains("add_task_note"));

    let mcp: Value =
        serde_json::from_str(&std::fs::read_to_string(capture.with_extension("mcp")).unwrap())
            .unwrap();
    assert!(mcp.get("error").is_none(), "MCP call failed: {mcp}");
    assert_eq!(
        mcp["initialized"]["result"]["protocolVersion"],
        "2024-11-05"
    );

    assert_eq!(
        mcp["status"]["result"]["isError"], true,
        "the injected server rejects the agent's own done"
    );
    let task = repo.get_task(task_id).unwrap();
    assert_eq!(
        task.status,
        Status::InProgress,
        "the agent cannot validate its own work; the user keeps the decision"
    );
    let notes = repo.list_task_notes(task_id).unwrap();
    assert!(
        notes
            .iter()
            .any(|note| note.content.contains("agent wrote through MCP")),
        "MCP note is visible in the shared store: {notes:?}"
    );
    assert!(
        notes
            .iter()
            .any(|note| note.content.contains("Agent run finished with fake")),
        "PMP writes exactly one closing note: {notes:?}"
    );
    assert_eq!(
        notes
            .iter()
            .filter(|note| note.content.contains("Agent run finished with fake"))
            .count(),
        1,
        "the closing note is not duplicated: {notes:?}"
    );

    sessions.cancel_all().await;
}
