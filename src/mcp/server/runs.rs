// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

use anyhow::Result;
use rmcp::ErrorData;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};

use crate::application;
use crate::domain::agent_run::AgentRun;

use super::outputs::Items;
use super::*;

#[tool_router(router = tool_router_runs, vis = "pub(super)")]
impl PmpServer {
    #[tool(
        name = "list_agent_runs",
        description = "List the recorded agent runs of a task, newest first. Each run reports the profile, session, status (running, finished, failed or cancelled), start and end times, stop reason, one-line summary and the transcript file path. Use to audit how a task was implemented and why a previous attempt ended.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        output_schema = output_schema::<Items<AgentRun>>()
    )]
    pub(super) async fn list_agent_runs(
        &self,
        Parameters(params): Parameters<ListAgentRunsParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let task_id = params.task_id;
        run_tool(
            self.repo.clone(),
            self.timeout,
            TASK_NOT_FOUND,
            move |repo| application::runs::history(repo.as_ref(), task_id),
        )
        .await
    }
}
