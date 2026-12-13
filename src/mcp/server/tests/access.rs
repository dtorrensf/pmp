// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Project scoping and read-only mode, exercised through the real
//! `ServerHandler` entry points.

use super::*;
use crate::db::repository::{NoteRepository, ProjectRepository, SummaryRepository, TaskRepository};
use crate::mcp::server::access::MUTATING_TOOLS;
use rmcp::ServerHandler;
use rmcp::model::{GetPromptRequestParams, GetPromptResult, SubscribeRequestParams};

struct Seed {
    repo: Arc<StubRepository>,
    alpha: i64,
    beta: i64,
    alpha_task: i64,
    alpha_version: i64,
    alpha_summary: i64,
    beta_task: i64,
    beta_version: i64,
    beta_summary: i64,
    beta_note: i64,
}

fn seed() -> Seed {
    let repo = Arc::new(StubRepository::default());
    let alpha = repo.create_project("Alpha", "", None).unwrap().id.unwrap();
    let beta = repo.create_project("Beta", "", None).unwrap().id.unwrap();
    let alpha_version = repo.default_version_id(alpha).unwrap();
    let alpha_task = repo
        .create_task(
            alpha,
            alpha_version,
            "Alpha task",
            "",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();
    let alpha_summary = repo
        .create_version_summary(alpha_version, "alpha summary", "{}")
        .unwrap()
        .id
        .unwrap();
    let beta_version = repo.default_version_id(beta).unwrap();
    let beta_task = repo
        .create_task(
            beta,
            beta_version,
            "Beta task",
            "",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();
    let beta_note = repo
        .add_task_note(beta_task, "beta note")
        .unwrap()
        .id
        .unwrap();
    let beta_summary = repo
        .create_version_summary(beta_version, "beta summary", "{}")
        .unwrap()
        .id
        .unwrap();
    Seed {
        repo,
        alpha,
        beta,
        alpha_task,
        alpha_version,
        alpha_summary,
        beta_task,
        beta_version,
        beta_summary,
        beta_note,
    }
}

fn scoped(seed: &Seed) -> PmpServer {
    PmpServer::new(seed.repo.clone()).with_project(seed.alpha)
}

fn scoped_read_only(seed: &Seed) -> PmpServer {
    PmpServer::new(seed.repo.clone())
        .with_project(seed.alpha)
        .with_read_only(true)
}

fn project_ids(result: &CallToolResult) -> Vec<i64> {
    let text = tool_text(result.clone());
    let projects: Vec<crate::domain::project::Project> = serde_json::from_str(&text).unwrap();
    projects
        .into_iter()
        .filter_map(|project| project.id)
        .collect()
}

#[tokio::test]
async fn scoped_server_lists_only_its_project() {
    let seed = seed();
    let server = scoped(&seed);

    let listed = server.list_projects().await.unwrap();
    assert_eq!(project_ids(&listed), vec![seed.alpha]);

    let tools: Vec<String> = server
        .tool_router
        .list_all()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();
    assert!(!tools.iter().any(|tool| tool == "create_project"));
    assert!(tools.iter().any(|tool| tool == "list_tasks"));
}

#[tokio::test]
async fn scoped_server_rejects_other_projects() {
    let seed = seed();
    let cases = [
        (
            "get_project",
            serde_json::json!({ "project_id": seed.beta }),
            "project not found",
        ),
        (
            "list_versions",
            serde_json::json!({ "project_id": seed.beta }),
            "project not found",
        ),
        (
            "list_tasks",
            serde_json::json!({ "project_id": seed.beta }),
            "project not found",
        ),
        (
            "list_tasks",
            serde_json::json!({ "project_id": seed.alpha, "version_id": seed.beta_version }),
            "version not found",
        ),
        (
            "create_version",
            serde_json::json!({ "project_id": seed.beta, "name": "v9" }),
            "project not found",
        ),
        (
            "create_task",
            serde_json::json!({
                "project_id": seed.beta,
                "version_id": seed.beta_version,
                "name": "Nope",
                "context": "x",
                "requirements": "x",
                "benefits": "x"
            }),
            "project not found",
        ),
        (
            "get_task",
            serde_json::json!({ "task_id": seed.beta_task }),
            "task not found",
        ),
        (
            "update_task_status",
            serde_json::json!({ "task_id": seed.beta_task, "status": "done" }),
            "task not found",
        ),
        (
            "get_task_dependencies",
            serde_json::json!({ "task_id": seed.beta_task }),
            "task not found",
        ),
        (
            "move_task",
            serde_json::json!({ "task_id": seed.alpha_task, "version_id": seed.beta_version }),
            "version not found",
        ),
        (
            "read_version_summary",
            serde_json::json!({ "version_id": seed.beta_version, "summary_id": seed.beta_summary }),
            "version not found",
        ),
        (
            "export_version_summary",
            serde_json::json!({ "summary_id": seed.beta_summary }),
            "summary not found",
        ),
        (
            "delete_task_note",
            serde_json::json!({ "note_id": seed.beta_note }),
            "note not found",
        ),
        (
            "set_task_dependencies",
            serde_json::json!({ "task_id": seed.alpha_task, "depends_on_ids": [seed.beta_task] }),
            "task not found",
        ),
    ];

    for (tool, arguments, message) in cases {
        let error = call_tool(scoped(&seed), tool, arguments).await.unwrap_err();
        assert_eq!(
            error.code,
            ErrorCode::RESOURCE_NOT_FOUND,
            "{tool}: {error:?}"
        );
        assert_eq!(error.message, message, "{tool}");
    }
}

#[tokio::test]
async fn scoped_server_cannot_create_a_project() {
    let seed = seed();
    let error = call_tool(
        scoped(&seed),
        "create_project",
        serde_json::json!({ "name": "Outside" }),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(
        error.data.as_ref().and_then(|data| data.get("code")),
        Some(&serde_json::json!("project_scope"))
    );
}

#[tokio::test]
async fn scoped_server_allows_its_own_records() {
    let seed = seed();
    for (tool, arguments) in [
        (
            "get_project",
            serde_json::json!({ "project_id": seed.alpha }),
        ),
        (
            "list_versions",
            serde_json::json!({ "project_id": seed.alpha }),
        ),
        (
            "list_tasks",
            serde_json::json!({ "project_id": seed.alpha }),
        ),
        (
            "get_task",
            serde_json::json!({ "task_id": seed.alpha_task }),
        ),
        (
            "update_task_status",
            serde_json::json!({ "task_id": seed.alpha_task, "status": "in_progress" }),
        ),
    ] {
        let result = call_tool(scoped(&seed), tool, arguments).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{tool}");
    }
}

#[tokio::test]
async fn scoped_resources_hide_other_projects() {
    let seed = seed();
    let server = scoped(&seed);

    let text = resource_text(server.read_resource("pmp://projects").await.unwrap());
    let projects: Vec<crate::domain::project::Project> = serde_json::from_str(&text).unwrap();
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0].id, Some(seed.alpha));

    for uri in [
        format!("pmp://projects/{}", seed.beta),
        format!("pmp://projects/{}/tasks", seed.beta),
        format!("pmp://projects/{}/versions", seed.beta),
        format!("pmp://versions/{}/tasks", seed.beta_version),
        format!("pmp://versions/{}/summaries", seed.beta_version),
        format!("pmp://summaries/{}", seed.beta_summary),
    ] {
        let error = server.read_resource(&uri).await.unwrap_err();
        assert_eq!(
            error.code,
            ErrorCode::RESOURCE_NOT_FOUND,
            "{uri}: {error:?}"
        );
        assert_eq!(error.message, "resource not found", "{uri}");
    }
}

#[tokio::test]
async fn read_only_hides_every_mutating_tool() {
    let seed = seed();
    let server = PmpServer::new(seed.repo.clone()).with_read_only(true);
    let tools: Vec<String> = server
        .tool_router
        .list_all()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();

    for name in MUTATING_TOOLS {
        assert!(!tools.iter().any(|tool| tool == name), "{name} is hidden");
    }
    for name in [
        "list_projects",
        "get_project",
        "list_versions",
        "list_tasks",
        "get_task",
        "get_task_dependencies",
        "list_task_notes",
        "list_agent_runs",
        "preview_compact_version",
        "read_version_summary",
    ] {
        assert!(tools.iter().any(|tool| tool == name), "{name} is listed");
    }
}

#[tokio::test]
async fn read_only_rejects_mutations_with_a_clear_code() {
    let seed = seed();
    let result = call_tool(
        PmpServer::new(seed.repo.clone()).with_read_only(true),
        "update_task_status",
        serde_json::json!({ "task_id": seed.alpha_task, "status": "done" }),
    )
    .await
    .unwrap();
    assert_eq!(result.is_error, Some(true));
    assert!(tool_text(result.clone()).contains("read-only"));
    let info = tool_error_info(&result);
    assert_eq!(info["code"], "read_only");
    assert_eq!(info["tool"], "update_task_status");
}

#[tokio::test]
async fn read_only_keeps_read_tools_working() {
    let seed = seed();
    let result = call_tool(
        PmpServer::new(seed.repo.clone()).with_read_only(true),
        "list_tasks",
        serde_json::json!({ "project_id": seed.alpha }),
    )
    .await
    .unwrap();
    assert_ne!(result.is_error, Some(true));
}

#[tokio::test]
async fn scoped_read_only_scopes_reads_and_hides_mutations() {
    let seed = seed();
    let server = scoped_read_only(&seed);
    let tools: Vec<String> = server
        .tool_router
        .list_all()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();
    assert!(!tools.iter().any(|tool| tool == "create_project"));
    assert!(tools.iter().any(|tool| tool == "list_tasks"));
    assert!(!tools.iter().any(|tool| tool == "update_task_status"));

    let error = call_tool(
        scoped_read_only(&seed),
        "list_tasks",
        serde_json::json!({ "project_id": seed.beta }),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::RESOURCE_NOT_FOUND);
    assert_eq!(error.message, "project not found");

    let result = call_tool(
        scoped_read_only(&seed),
        "delete_task",
        serde_json::json!({ "task_id": seed.beta_task }),
    )
    .await
    .unwrap();
    assert_eq!(tool_error_info(&result)["code"], "read_only");
}

#[tokio::test]
// The legacy `resources/subscribe` path must keep working for older clients.
#[allow(deprecated)]
async fn subscription_accepts_known_uris_and_rejects_others() {
    let seed = seed();
    let mut server = scoped(&seed);
    for uri in [
        "pmp://projects".to_string(),
        format!("pmp://projects/{}", seed.alpha),
        format!("pmp://projects/{}/tasks", seed.alpha),
        format!("pmp://projects/{}/stats", seed.alpha),
        format!("pmp://versions/{}/summaries", seed.alpha_version),
        format!("pmp://versions/{}/stats", seed.alpha_version),
        format!("pmp://summaries/{}", seed.alpha_summary),
    ] {
        let (client, server_stream) = tokio::io::duplex(256);
        let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, _, _>(
            server,
            server_stream,
            None,
        );
        let context = rmcp::service::RequestContext::new(
            rmcp::model::NumberOrString::Number(1),
            running.peer().clone(),
        );
        let result = ServerHandler::subscribe(
            running.service(),
            SubscribeRequestParams::new(uri.clone()),
            context,
        )
        .await;
        drop(client);
        drop(running);
        assert!(result.is_ok(), "{uri}");
        // `server` was moved; recreate it for the next iteration.
        server = scoped(&seed);
    }

    let (client, server_stream) = tokio::io::duplex(256);
    let running =
        rmcp::service::serve_directly::<rmcp::RoleServer, _, _, _, _>(server, server_stream, None);
    let context = rmcp::service::RequestContext::new(
        rmcp::model::NumberOrString::Number(1),
        running.peer().clone(),
    );
    let error = ServerHandler::subscribe(
        running.service(),
        SubscribeRequestParams::new("pmp://unknown"),
        context,
    )
    .await
    .unwrap_err();
    drop(client);
    drop(running);
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);

    let (client, server_stream) = tokio::io::duplex(256);
    let running = rmcp::service::serve_directly::<rmcp::RoleServer, _, _, _, _>(
        scoped(&seed),
        server_stream,
        None,
    );
    let context = rmcp::service::RequestContext::new(
        rmcp::model::NumberOrString::Number(1),
        running.peer().clone(),
    );
    let error = ServerHandler::subscribe(
        running.service(),
        SubscribeRequestParams::new(format!("pmp://projects/{}", seed.beta)),
        context,
    )
    .await
    .unwrap_err();
    drop(client);
    drop(running);
    assert_eq!(error.code, ErrorCode::RESOURCE_NOT_FOUND);
}

async fn get_prompt(
    server: PmpServer,
    name: &str,
    arguments: serde_json::Value,
) -> Result<GetPromptResult, ErrorData> {
    let request = GetPromptRequestParams::new(name)
        .with_arguments(arguments.as_object().cloned().unwrap_or_default());
    let (client, server_stream) = tokio::io::duplex(1024);
    let running =
        rmcp::service::serve_directly::<rmcp::RoleServer, _, _, _, _>(server, server_stream, None);
    let context = rmcp::service::RequestContext::new(
        rmcp::model::NumberOrString::Number(1),
        running.peer().clone(),
    );
    let result = ServerHandler::get_prompt(running.service(), request, context).await;
    drop(client);
    drop(running);
    result.map(completed_prompt)
}

#[tokio::test]
async fn scoped_prompts_reject_other_projects() {
    let seed = seed();
    let error = get_prompt(
        scoped(&seed),
        "implement-task",
        serde_json::json!({ "task_id": seed.beta_task.to_string() }),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.message, "task not found");

    let error = get_prompt(
        scoped(&seed),
        "plan-version",
        serde_json::json!({ "version_id": seed.beta_version.to_string() }),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    assert_eq!(error.message, "version not found");

    let result = get_prompt(
        scoped(&seed),
        "plan-version",
        serde_json::json!({ "version_id": seed.repo.default_version_id(seed.alpha).unwrap().to_string() }),
    )
    .await;
    assert!(result.is_ok());
}
