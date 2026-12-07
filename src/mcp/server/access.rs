// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Access policy for the MCP server: project scoping, read-only mode and the
//! resource URIs that a mutation changes.
//!
//! The policy is applied in `call_tool`, the single entry point for every
//! tool, so a new tool is protected by adding its name to [`MUTATING_TOOLS`]
//! (or by giving it one of the scoped id arguments). Resources and prompts
//! check the scope with the same helpers.

use std::collections::BTreeSet;

use rmcp::ErrorData;
use rmcp::model::{CallToolResult, ContentBlock, ErrorCode, JsonObject};

use super::PmpServer;
use super::common::{
    PROJECTS_PREFIX, PROJECTS_URI, SUMMARIES_PREFIX, VERSIONS_PREFIX, execute_repository,
    json_content,
};
use crate::mcp::cli::McpOptions;

/// Every tool that changes PMP data or writes a file. Read-only servers hide
/// these from `tools/list` and reject direct calls with a clear error. The
/// list is checked against the tool annotations by a contract test.
pub(super) const MUTATING_TOOLS: &[&str] = &[
    "create_project",
    "update_project",
    "delete_project",
    "create_version",
    "update_version",
    "delete_version",
    "create_task",
    "create_tasks_batch",
    "update_task",
    "update_task_status",
    "update_task_priority",
    "move_task",
    "delete_task",
    "claim_next_task",
    "add_task_dependency",
    "remove_task_dependency",
    "set_task_dependencies",
    "add_task_note",
    "delete_task_note",
    "compact_version",
    "delete_version_summary",
    "export_version_summary",
    "export_release_notes",
];

/// Ids found in a tool call, used to check the scope and to address the
/// resource-updated notifications.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ScopeIds {
    pub project_id: Option<i64>,
    pub version_id: Option<i64>,
    pub task_id: Option<i64>,
    /// Other versions touched by the call, such as the target of `move_task`.
    pub extra_versions: Vec<i64>,
}

pub(super) fn is_mutating(tool: &str) -> bool {
    MUTATING_TOOLS.contains(&tool)
}

/// Whether a successful call changes stored data (and therefore deserves a
/// resources notification). The export tools write a file but change no PMP
/// record.
pub(super) fn changes_data(tool: &str) -> bool {
    is_mutating(tool) && !matches!(tool, "export_version_summary" | "export_release_notes")
}

impl PmpServer {
    /// Applies the command-line access policy. The router is rebuilt so that
    /// calling a builder twice cannot leave stale disabled tools behind.
    pub fn with_options(mut self, options: McpOptions) -> Self {
        self.project_id = options.project_id;
        self.run_id = options.run_id;
        self.task_id = options.task_id;
        self.read_only = options.read_only;
        self.rebuild_tool_router();
        self
    }

    /// Restricts tools and resources to one project.
    pub fn with_project(mut self, project_id: i64) -> Self {
        self.project_id = Some(project_id);
        self.rebuild_tool_router();
        self
    }

    /// Hides and rejects every mutating tool.
    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self.rebuild_tool_router();
        self
    }

    pub fn project_scope(&self) -> Option<i64> {
        self.project_id
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// The ACP run this server was injected into, when it is a run server.
    pub fn run_context(&self) -> Option<(i64, i64)> {
        self.run_id.zip(self.task_id)
    }

    fn rebuild_tool_router(&mut self) {
        self.tool_router = Self::tool_router();
        if self.read_only {
            for name in MUTATING_TOOLS {
                self.tool_router.disable_route(*name);
            }
        }
        if self.project_id.is_some() {
            // A scoped server must not create a project outside its scope.
            self.tool_router.disable_route("create_project");
        }
    }

    /// Rejection returned to a client that calls a hidden mutating tool.
    pub(super) fn read_only_error(tool: &str) -> Result<CallToolResult, ErrorData> {
        let info = serde_json::json!({ "code": "read_only", "tool": tool });
        Ok(CallToolResult::error(vec![
            ContentBlock::text(format!(
                "tool '{tool}' is not available: this MCP server is read-only; \
                 start pmp mcp without --read-only to allow changes"
            )),
            json_content(&info)?,
        ]))
    }

    /// Checks the project scope of one call.
    ///
    /// Out-of-scope ids are reported exactly like missing ones so a scoped
    /// client cannot discover records from other projects. With no scope this
    /// only extracts the ids used by the notification layer.
    pub(super) async fn guard_scope(
        &self,
        tool: &str,
        arguments: Option<&JsonObject>,
    ) -> Result<ScopeIds, ErrorData> {
        let mut ids = ScopeIds::from_arguments(arguments);
        let Some(scope) = self.project_id else {
            // A mutation still needs the owning project and version so the
            // resources/updated notifications can address the right URIs.
            if is_mutating(tool) {
                self.resolve_notification_ids(&mut ids, arguments).await?;
            }
            return Ok(ids);
        };

        if tool == "create_project" {
            return Err(ErrorData::invalid_params(
                "create_project is not available in a project-scoped server",
                Some(serde_json::json!({ "code": "project_scope" })),
            ));
        }

        if ids.project_id.is_some_and(|project_id| project_id != scope) {
            return Err(not_found("project"));
        }

        if let Some(version_id) = ids.version_id {
            let owner = self.project_of_version(version_id).await?;
            if owner != scope || ids.project_id.is_some_and(|current| current != owner) {
                return Err(not_found("version"));
            }
            ids.project_id.get_or_insert(owner);
        }

        if let Some(task_id) = ids.task_id {
            let (owner, version_id) = self.project_of_task(task_id).await?;
            if owner != scope {
                return Err(not_found("task"));
            }
            if let Some(current) = ids.version_id {
                if current != version_id {
                    // `move_task` names the target version and the task names
                    // its source version: notify both, and keep the target.
                    ids.extra_versions.push(version_id);
                }
            } else {
                ids.version_id = Some(version_id);
            }
            ids.project_id.get_or_insert(owner);
        }

        if let Some(depends_on_id) = arg_i64(arguments, "depends_on_id") {
            let (project_id, _) = self.project_of_task(depends_on_id).await?;
            if project_id != scope {
                return Err(not_found("task"));
            }
        }
        for depends_on_id in arg_i64_array(arguments, "depends_on_ids") {
            let (project_id, _) = self.project_of_task(depends_on_id).await?;
            if project_id != scope {
                return Err(not_found("task"));
            }
        }

        if let Some(note_id) = arg_i64(arguments, "note_id") {
            let (project_id, version_id, task_id) = self.project_of_note(note_id).await?;
            if project_id != scope {
                return Err(not_found("note"));
            }
            ids.project_id.get_or_insert(project_id);
            ids.version_id.get_or_insert(version_id);
            ids.task_id.get_or_insert(task_id);
        }

        if let Some(summary_id) = arg_i64(arguments, "summary_id") {
            let (project_id, version_id) = self.project_of_summary(summary_id).await?;
            if project_id != scope {
                return Err(not_found("summary"));
            }
            if ids.version_id.is_some_and(|current| current != version_id) {
                return Err(not_found("summary"));
            }
            ids.project_id.get_or_insert(project_id);
            ids.version_id.get_or_insert(version_id);
        }

        Ok(ids)
    }

    /// Fills the ids that a mutation did not receive directly (a task only
    /// names its id, for example). Used for notifications on unscoped
    /// servers; scoped servers resolve the same ids while checking access.
    async fn resolve_notification_ids(
        &self,
        ids: &mut ScopeIds,
        arguments: Option<&JsonObject>,
    ) -> Result<(), ErrorData> {
        if let (Some(version_id), None) = (ids.version_id, ids.project_id) {
            ids.project_id = Some(self.project_of_version(version_id).await?);
        }
        if let Some(task_id) = ids.task_id {
            let (owner, version_id) = self.project_of_task(task_id).await?;
            if let Some(current) = ids.version_id {
                if current != version_id {
                    ids.extra_versions.push(version_id);
                }
            } else {
                ids.version_id = Some(version_id);
            }
            ids.project_id.get_or_insert(owner);
        }
        if let Some(note_id) = arg_i64(arguments, "note_id") {
            let (owner, version_id, task_id) = self.project_of_note(note_id).await?;
            ids.project_id.get_or_insert(owner);
            ids.version_id.get_or_insert(version_id);
            ids.task_id.get_or_insert(task_id);
        }
        if let Some(summary_id) = arg_i64(arguments, "summary_id") {
            let (owner, version_id) = self.project_of_summary(summary_id).await?;
            ids.project_id.get_or_insert(owner);
            ids.version_id.get_or_insert(version_id);
        }
        Ok(())
    }

    pub(super) async fn project_of_version(&self, version_id: i64) -> Result<i64, ErrorData> {
        let result = execute_repository(self.repo.clone(), self.timeout, move |repo| {
            repo.get_version(version_id)
        })
        .await?;
        result
            .map(|version| version.project_id)
            .map_err(|error| lookup_error(error, "version"))
    }

    pub(super) async fn project_of_task(&self, task_id: i64) -> Result<(i64, i64), ErrorData> {
        let result = execute_repository(self.repo.clone(), self.timeout, move |repo| {
            repo.get_task(task_id)
        })
        .await?;
        result
            .map(|task| (task.project_id, task.version_id))
            .map_err(|error| lookup_error(error, "task"))
    }

    pub(super) async fn project_of_note(&self, note_id: i64) -> Result<(i64, i64, i64), ErrorData> {
        let note = execute_repository(self.repo.clone(), self.timeout, move |repo| {
            repo.get_task_note(note_id)
        })
        .await?
        .map_err(|error| lookup_error(error, "note"))?;
        let (project_id, version_id) = self.project_of_task(note.task_id).await?;
        Ok((project_id, version_id, note.task_id))
    }

    pub(super) async fn project_of_summary(
        &self,
        summary_id: i64,
    ) -> Result<(i64, i64), ErrorData> {
        let summary = execute_repository(self.repo.clone(), self.timeout, move |repo| {
            repo.get_version_summary(summary_id)
        })
        .await?
        .map_err(|error| lookup_error(error, "summary"))?;
        let project_id = self.project_of_version(summary.version_id).await?;
        Ok((project_id, summary.version_id))
    }

    /// Project URI plus the collections whose content changed by this call.
    pub(super) fn change_uris(
        &self,
        ids: &ScopeIds,
        arguments: Option<&JsonObject>,
    ) -> Vec<String> {
        let mut uris = BTreeSet::new();
        uris.insert(PROJECTS_URI.to_string());

        if let Some(project_id) = ids.project_id {
            uris.insert(format!("{PROJECTS_PREFIX}{project_id}"));
            uris.insert(format!("{PROJECTS_PREFIX}{project_id}/tasks"));
            uris.insert(format!("{PROJECTS_PREFIX}{project_id}/versions"));
            uris.insert(format!("{PROJECTS_PREFIX}{project_id}/stats"));
        }

        let mut versions = ids.extra_versions.clone();
        if let Some(version_id) = ids.version_id {
            versions.push(version_id);
        }
        for version_id in versions {
            uris.insert(format!("{VERSIONS_PREFIX}{version_id}/tasks"));
            uris.insert(format!("{VERSIONS_PREFIX}{version_id}/summaries"));
            uris.insert(format!("{VERSIONS_PREFIX}{version_id}/stats"));
        }

        if let Some(summary_id) = arg_i64(arguments, "summary_id") {
            uris.insert(format!("{SUMMARIES_PREFIX}{summary_id}"));
        }

        // `create_project` has no id yet; the projects collection is enough
        // for the client to refetch it.
        uris.into_iter().collect()
    }
}

impl ScopeIds {
    fn from_arguments(arguments: Option<&JsonObject>) -> Self {
        Self {
            project_id: arg_i64(arguments, "project_id"),
            version_id: arg_i64(arguments, "version_id"),
            task_id: arg_i64(arguments, "task_id"),
            extra_versions: Vec::new(),
        }
    }
}

fn arg_i64(arguments: Option<&JsonObject>, key: &str) -> Option<i64> {
    arguments?.get(key)?.as_i64()
}

fn arg_i64_array(arguments: Option<&JsonObject>, key: &str) -> Vec<i64> {
    arguments
        .and_then(|arguments| arguments.get(key))
        .and_then(|value| value.as_array())
        .map(|values| values.iter().filter_map(|value| value.as_i64()).collect())
        .unwrap_or_default()
}

fn not_found(resource: &str) -> ErrorData {
    ErrorData::new(
        ErrorCode::RESOURCE_NOT_FOUND,
        format!("{resource} not found"),
        Some(serde_json::json!({ "code": "not_found" })),
    )
}

fn lookup_error(error: crate::domain::error::AppError, resource: &str) -> ErrorData {
    match error {
        crate::domain::error::AppError::NotFound => not_found(resource),
        other => super::common::app_error_to_mcp(other),
    }
}
