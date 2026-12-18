// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use crate::db::repository::RunRepository;
use crate::domain::agent_run::{AgentRun, AgentRunStatus};

fn task_with_runs(repo: &StubRepository) -> i64 {
    let project = repo.create_project("Alpha", "", None).unwrap();
    let pid = project.id.unwrap();
    let task_id = repo
        .create_task(
            pid,
            repo.default_version_id(pid).unwrap(),
            "Task",
            "",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();
    let first = repo.begin_agent_run(task_id, "claude", "sess-1").unwrap();
    repo.finish_agent_run(
        first.id.unwrap(),
        AgentRunStatus::Finished,
        Some("end_turn"),
        "Agent run finished with claude (end_turn).",
        "Agent run finished with claude (end_turn).\n\nDone.",
    )
    .unwrap();
    repo.begin_agent_run(task_id, "codex", "sess-2").unwrap();
    task_id
}

#[tokio::test]
async fn list_agent_runs_returns_the_history_newest_first() {
    let (server, repo) = server();
    let task_id = task_with_runs(&repo);

    let result = server
        .list_agent_runs(Parameters(ListAgentRunsParams { task_id }))
        .await
        .unwrap();
    let text = tool_text(result);
    let runs: Vec<AgentRun> = serde_json::from_str(&text).unwrap();

    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].agent_profile, "codex");
    assert_eq!(runs[0].status, AgentRunStatus::Running);
    assert_eq!(runs[1].agent_profile, "claude");
    assert_eq!(runs[1].status, AgentRunStatus::Finished);
    assert_eq!(runs[1].stop_reason.as_deref(), Some("end_turn"));
}

#[tokio::test]
async fn list_agent_runs_unknown_task_returns_not_found() {
    let (server, _repo) = server();

    let result = server
        .list_agent_runs(Parameters(ListAgentRunsParams { task_id: 999 }))
        .await
        .unwrap();
    let error = tool_error_info(&result);
    assert_eq!(error["code"], "not_found");
    assert!(tool_text(result).contains("task not found"));
}
