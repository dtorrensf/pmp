// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

use anyhow::Result;
use rmcp::ErrorData;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};

use crate::application;
use crate::application::stats::{ProjectStats, VersionStats};

use super::*;

#[tool_router(router = tool_router_stats, vis = "pub(super)")]
impl PmpServer {
    #[tool(
        name = "get_project_stats",
        description = "Aggregate metrics of a whole project across its versions: task counts by status and priority, completion percentage, todo tasks ready vs blocked by dependencies, the pending tasks with the most dependents (bottlenecks) and completions of the last 14 days. Use before planning or reprioritizing work, or to answer how a project is progressing.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        output_schema = output_schema::<ProjectStats>()
    )]
    pub(super) async fn get_project_stats(
        &self,
        Parameters(params): Parameters<ProjectIdParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let project_id = params.project_id;
        run_tool(
            self.repo.clone(),
            self.timeout,
            PROJECT_NOT_FOUND,
            move |repo| application::stats::project_stats(repo.as_ref(), project_id),
        )
        .await
    }

    #[tool(
        name = "get_version_stats",
        description = "Aggregate metrics of one version: task counts by status and priority, completion percentage, todo tasks ready vs blocked by dependencies, the pending tasks with the most dependents (bottlenecks) and completions of the last 14 days. Use before planning, prioritizing or compacting a release.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        output_schema = output_schema::<VersionStats>()
    )]
    pub(super) async fn get_version_stats(
        &self,
        Parameters(params): Parameters<VersionIdParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let version_id = params.version_id;
        run_tool(
            self.repo.clone(),
            self.timeout,
            VERSION_NOT_FOUND,
            move |repo| application::stats::version_stats(repo.as_ref(), version_id),
        )
        .await
    }
}
