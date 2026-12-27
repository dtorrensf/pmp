// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

mod access;
mod contract;
mod dependencies;
mod errors;
mod notes;
mod projects;
mod prompts;
mod protocol;
mod ready;
mod records;
mod resources;
mod runs;
mod schema;
mod search;
mod stats;
mod structured;
mod summaries;
mod tasks;
mod versions;

use crate::db::repository::RepositoryPolicy;
use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResponse, CallToolResult, ErrorCode, GetPromptResponse, GetPromptResult,
    ReadResourceResult, ResourceContents,
};

use crate::application::tasks::TaskSummary;
use crate::db::repository::{
    DependencyRepository, NoteRepository, ProjectRepository, RunRepository, SnapshotRepository,
    SummaryRepository, TaskRepository, VersionRepository,
};
use crate::db::stub::StubRepository;
use crate::domain::error::AppError;
use crate::domain::project::Project;
use crate::domain::snapshot::{DataSnapshot, SnapshotCounts};
use crate::domain::task::{Priority, Status, Task, TaskNote};
use crate::domain::validation::MAX_TEXT_LEN;
use crate::domain::version::{Version, VersionStatus};
use crate::domain::version_summary::VersionSummary;
use crate::mcp::server::PriorityParam;

use crate::domain::task_description::compose_description;
use crate::mcp::server::{
    AddTaskNoteParams, CompactVersionParams, CreateProjectParams, CreateTaskParams,
    CreateVersionParams, DeleteVersionSummaryParams, ExportVersionSummaryParams,
    ListTaskNotesParams, ListTasksParams, ListVersionSummariesParams, ListVersionsParams,
    MAX_RESPONSE_BYTES, MoveTaskParams, NoteIdParams, PmpServer, ReadVersionSummaryParams,
    SetTaskDependenciesParams, TaskDependencyParams, TaskIdParams, UpdateProjectParams,
    UpdateTaskParams, UpdateTaskPriorityParams, UpdateTaskStatusParams, UpdateVersionParams,
    VersionIdParams, app_error_to_mcp, json_content, paginate_page,
};

use crate::mcp::server::*;

fn server() -> (PmpServer, Arc<StubRepository>) {
    let repo = Arc::new(StubRepository::default());
    (PmpServer::new(repo.clone()), repo)
}

fn seeded_server() -> (PmpServer, Arc<StubRepository>, i64) {
    let (server, repo) = server();
    let project = repo.create_project("Alpha", "", None).unwrap();
    let pid = project.id.unwrap();
    repo.create_task(
        pid,
        repo.default_version_id(pid).unwrap(),
        "Low Todo",
        "",
        Status::Todo,
        Priority::Low,
    )
    .unwrap();
    repo.create_task(
        pid,
        repo.default_version_id(pid).unwrap(),
        "High Done",
        "",
        Status::Done,
        Priority::High,
    )
    .unwrap();
    repo.create_task(
        pid,
        repo.default_version_id(pid).unwrap(),
        "Medium InProgress",
        "",
        Status::InProgress,
        Priority::Medium,
    )
    .unwrap();
    (server, repo, pid)
}

/// The structured `ErrorInfo` block a tool error carries next to its text.
fn tool_error_info(result: &CallToolResult) -> serde_json::Value {
    let raw = result
        .content
        .iter()
        .skip(1)
        .find_map(|content| content.as_text().map(|text| text.text.clone()))
        .expect("tool error should carry a structured block");
    serde_json::from_str(&raw).expect("structured block should be json")
}

/// Unwraps a completed `tools/call` response. PMP tools never ask the client
/// for extra input, so an MRTR round-trip would be a bug in the server.
fn completed_tool(response: CallToolResponse) -> CallToolResult {
    match response {
        CallToolResponse::Complete(result) => result,
        other => panic!("expected a completed tool response, got {other:?}"),
    }
}

/// Unwraps a completed `prompts/get` response.
fn completed_prompt(response: GetPromptResponse) -> GetPromptResult {
    match response {
        GetPromptResponse::Complete(result) => result,
        other => panic!("expected a completed prompt response, got {other:?}"),
    }
}

/// Runs one tool through the real `ServerHandler::call_tool` entry point, so
/// the access guard, read-only rejection and notifications are exercised.
async fn call_tool(
    server: PmpServer,
    name: &str,
    arguments: serde_json::Value,
) -> Result<CallToolResult, ErrorData> {
    let request = rmcp::model::CallToolRequestParams::new(name.to_string())
        .with_arguments(arguments.as_object().cloned().unwrap_or_default());
    let (client, server_stream) = tokio::io::duplex(4096);
    let running =
        rmcp::service::serve_directly::<rmcp::RoleServer, _, _, _, _>(server, server_stream, None);
    let context = rmcp::service::RequestContext::new(
        rmcp::model::NumberOrString::Number(1),
        running.peer().clone(),
    );
    let result = rmcp::ServerHandler::call_tool(running.service(), request, context).await;
    drop(client);
    drop(running);
    result.map(completed_tool)
}

fn tool_text(result: CallToolResult) -> String {
    result
        .content
        .into_iter()
        .next()
        .and_then(|c| c.as_text().map(|t| t.text.clone()))
        .expect("tool result should have text content")
}

/// Extracts the `tasks` array from a `list_tasks` page response. Items are
/// light summaries, so the description is not part of them.
fn page_tasks(text: &str) -> Vec<TaskSummary> {
    let page: serde_json::Value = serde_json::from_str(text).unwrap();
    serde_json::from_value(page["tasks"].clone()).unwrap()
}

struct FailingRepository;

impl ProjectRepository for FailingRepository {
    fn list_projects(&self) -> Result<Vec<Project>, AppError> {
        Ok(vec![])
    }

    fn create_project(&self, _: &str, _: &str, _: Option<&str>) -> Result<Project, AppError> {
        unimplemented!()
    }

    fn get_project(&self, _: i64) -> Result<Project, AppError> {
        Err(AppError::DbError(rusqlite::Error::InvalidQuery))
    }

    fn update_project(
        &self,
        _: i64,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<Project, AppError> {
        unimplemented!()
    }

    fn delete_project(&self, _: i64) -> Result<(), AppError> {
        unimplemented!()
    }
}

impl VersionRepository for FailingRepository {
    fn list_versions_by_project(&self, _: i64) -> Result<Vec<Version>, AppError> {
        Err(AppError::DbError(rusqlite::Error::InvalidQuery))
    }

    fn create_version_with_status(
        &self,
        _: i64,
        _: &str,
        _: &str,
        _: VersionStatus,
    ) -> Result<Version, AppError> {
        unimplemented!()
    }

    fn get_version(&self, _: i64) -> Result<Version, AppError> {
        unimplemented!()
    }

    fn update_version(
        &self,
        _: i64,
        _: &str,
        _: &str,
        _: VersionStatus,
    ) -> Result<Version, AppError> {
        unimplemented!()
    }

    fn delete_version(&self, _: i64) -> Result<(), AppError> {
        unimplemented!()
    }
}

impl TaskRepository for FailingRepository {
    fn list_tasks_by_project(&self, _: i64) -> Result<Vec<Task>, AppError> {
        Err(AppError::DbError(rusqlite::Error::InvalidQuery))
    }

    fn list_tasks_page(
        &self,
        _: &crate::db::repository::TaskFilter,
        _: u32,
        _: u32,
    ) -> Result<Vec<Task>, AppError> {
        Err(AppError::DbError(rusqlite::Error::InvalidQuery))
    }

    fn count_tasks(&self, _: &crate::db::repository::TaskFilter) -> Result<u64, AppError> {
        Err(AppError::DbError(rusqlite::Error::InvalidQuery))
    }

    fn list_ready_tasks(&self, _: i64, _: Option<i64>) -> Result<Vec<Task>, AppError> {
        Err(AppError::DbError(rusqlite::Error::InvalidQuery))
    }

    fn claim_next_ready_task(
        &self,
        _: i64,
        _: Option<i64>,
        _: Option<&str>,
    ) -> Result<Task, AppError> {
        Err(AppError::DbError(rusqlite::Error::InvalidQuery))
    }

    fn create_task(
        &self,
        _: i64,
        _: i64,
        _: &str,
        _: &str,
        _: Status,
        _: Priority,
    ) -> Result<Task, AppError> {
        unimplemented!()
    }

    fn create_tasks_batch(
        &self,
        _: i64,
        _: i64,
        _: &[crate::domain::task_batch::TaskBatchItem],
    ) -> Result<Vec<Task>, AppError> {
        unimplemented!()
    }

    fn list_tasks_by_version(&self, _: i64) -> Result<Vec<Task>, AppError> {
        Err(AppError::DbError(rusqlite::Error::InvalidQuery))
    }

    fn get_task(&self, _: i64) -> Result<Task, AppError> {
        unimplemented!()
    }

    fn update_task(
        &self,
        _: i64,
        _: &str,
        _: &str,
        _: Status,
        _: Priority,
    ) -> Result<Task, AppError> {
        unimplemented!()
    }

    fn update_task_status(&self, _: i64, _: Status) -> Result<Task, AppError> {
        unimplemented!()
    }

    fn update_task_priority(&self, _: i64, _: Priority) -> Result<Task, AppError> {
        unimplemented!()
    }

    fn move_task(&self, _: i64, _: i64) -> Result<Task, AppError> {
        unimplemented!()
    }

    fn delete_task(&self, _: i64) -> Result<(), AppError> {
        unimplemented!()
    }

    fn delete_done_tasks_by_version(&self, _: i64) -> Result<(), AppError> {
        unimplemented!()
    }
}

impl DependencyRepository for FailingRepository {
    fn add_dependency(&self, _: i64, _: i64) -> Result<(), AppError> {
        unimplemented!()
    }

    fn remove_dependency(&self, _: i64, _: i64) -> Result<(), AppError> {
        unimplemented!()
    }

    fn set_dependencies(&self, _: i64, _: &[i64]) -> Result<(), AppError> {
        unimplemented!()
    }

    fn get_dependencies(&self, _: i64) -> Result<Vec<i64>, AppError> {
        unimplemented!()
    }

    fn has_incomplete_dependencies(&self, _: i64) -> Result<bool, AppError> {
        unimplemented!()
    }

    fn get_dependents(&self, _: i64) -> Result<Vec<i64>, AppError> {
        unimplemented!()
    }

    fn dependency_counts(
        &self,
        _: &[i64],
    ) -> Result<std::collections::HashMap<i64, crate::db::repository::DependencyCounts>, AppError>
    {
        unimplemented!()
    }

    fn would_create_cycle(&self, _: i64, _: i64) -> Result<bool, AppError> {
        unimplemented!()
    }
}

impl NoteRepository for FailingRepository {
    fn list_task_notes(&self, _: i64) -> Result<Vec<TaskNote>, AppError> {
        unimplemented!()
    }

    fn add_task_note(&self, _: i64, _: &str) -> Result<TaskNote, AppError> {
        unimplemented!()
    }

    fn get_task_note(&self, _: i64) -> Result<TaskNote, AppError> {
        unimplemented!()
    }

    fn delete_task_note(&self, _: i64) -> Result<(), AppError> {
        unimplemented!()
    }
}

impl crate::db::repository::RunRepository for FailingRepository {
    fn begin_agent_run(
        &self,
        _: i64,
        _: &str,
        _: &str,
    ) -> Result<crate::domain::agent_run::AgentRun, AppError> {
        unimplemented!()
    }

    fn set_agent_run_transcript(&self, _: i64, _: &str) -> Result<(), AppError> {
        unimplemented!()
    }

    fn set_agent_run_session(&self, _: i64, _: &str) -> Result<(), AppError> {
        unimplemented!()
    }

    fn set_agent_run_model(&self, _: i64, _: Option<&str>) -> Result<(), AppError> {
        unimplemented!()
    }

    fn attach_agent_run_workspace(
        &self,
        _: i64,
        _: &crate::domain::agent_run::RunWorkspace,
    ) -> Result<(), AppError> {
        unimplemented!()
    }

    fn set_agent_run_cleanup_state(
        &self,
        _: i64,
        _: crate::domain::agent_run::CleanupState,
    ) -> Result<(), AppError> {
        unimplemented!()
    }

    fn reopen_agent_run(&self, _: i64) -> Result<crate::domain::agent_run::AgentRun, AppError> {
        unimplemented!()
    }

    fn finish_agent_run(
        &self,
        _: i64,
        _: crate::domain::agent_run::AgentRunStatus,
        _: Option<&str>,
        _: &str,
        _: &str,
    ) -> Result<crate::domain::agent_run::AgentRun, AppError> {
        unimplemented!()
    }

    fn list_agent_runs(&self, _: i64) -> Result<Vec<crate::domain::agent_run::AgentRun>, AppError> {
        unimplemented!()
    }

    fn get_agent_run(&self, _: i64) -> Result<crate::domain::agent_run::AgentRun, AppError> {
        unimplemented!()
    }
}

impl SummaryRepository for FailingRepository {
    fn list_version_summaries(&self, _: i64) -> Result<Vec<VersionSummary>, AppError> {
        unimplemented!()
    }

    fn get_version_summary(&self, _: i64) -> Result<VersionSummary, AppError> {
        unimplemented!()
    }

    fn create_version_summary(&self, _: i64, _: &str, _: &str) -> Result<VersionSummary, AppError> {
        unimplemented!()
    }

    fn delete_version_summary(&self, _: i64) -> Result<(), AppError> {
        unimplemented!()
    }

    fn compact_version(&self, _: i64, _: &str, _: &str) -> Result<VersionSummary, AppError> {
        unimplemented!()
    }
}

impl SnapshotRepository for FailingRepository {
    fn export_snapshot(&self) -> Result<DataSnapshot, AppError> {
        unimplemented!()
    }

    fn import_snapshot(&self, _: &DataSnapshot, _: bool) -> Result<SnapshotCounts, AppError> {
        unimplemented!()
    }
}

async fn write_json_line<W>(writer: &mut W, value: &serde_json::Value)
where
    W: tokio::io::AsyncWriteExt + Unpin,
{
    let mut text = value.to_string();
    text.push('\n');
    writer.write_all(text.as_bytes()).await.unwrap();
    writer.flush().await.unwrap();
}

async fn read_json_line<R>(reader: &mut R) -> serde_json::Value
where
    R: tokio::io::AsyncBufReadExt + Unpin,
{
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap_or_else(|_| panic!("expected json, got: {line:?}"))
}

fn resource_text(result: ReadResourceResult) -> String {
    match result.contents.into_iter().next().unwrap() {
        ResourceContents::TextResourceContents { text, .. } => text,
        other => panic!("unexpected resource contents: {other:?}"),
    }
}
