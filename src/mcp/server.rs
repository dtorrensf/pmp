// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use rmcp::ErrorData;
use rmcp::handler::server::ServerHandler;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ListResourceTemplatesResult, ListResourcesResult,
    ReadResourceRequestParams, ReadResourceResponse, ResourceUpdatedNotificationParam,
    ServerCapabilities, ServerConfig, SubscribeRequestParams, SubscriptionFilter,
    UnsubscribeRequestParams,
};
use rmcp::service::{Peer, RequestContext, RoleServer, SubscriptionContext};
use rmcp::{prompt_handler, tool_handler};

use crate::config::DEFAULT_MCP_TIMEOUT;
use crate::db::repository::Repository;

mod access;
mod common;
mod dependencies;
mod notes;
mod outputs;
mod params;
mod projects;
mod prompts;
mod resources;
mod runs;
mod stats;
mod summaries;
mod tasks;
#[cfg(test)]
mod tests;
mod versions;

use common::*;
pub use params::*;

pub struct PmpServer {
    pub(super) repo: Arc<dyn Repository>,
    /// Upper bound for one repository operation, from the unified config.
    pub(super) timeout: Duration,
    /// Every tool, with the disabled set applied from the access policy.
    pub(super) tool_router: ToolRouter<Self>,
    /// When set, tools and resources only see this project.
    pub(super) project_id: Option<i64>,
    /// ACP run that owns this injected server, when it is one.
    pub(super) run_id: Option<i64>,
    /// Task that injected run is implementing, when known.
    pub(super) task_id: Option<i64>,
    /// When set, mutating tools are hidden and rejected.
    pub(super) read_only: bool,
    /// Directory where Markdown exports are written, injected from `Paths`.
    pub(super) exports_dir: Option<PathBuf>,
    /// Resource URIs the client subscribed to with the legacy `resources/subscribe`
    /// request (protocol versions before 2026-07-28).
    subscriptions: Mutex<HashSet<String>>,
    /// Active `subscriptions/listen` streams (protocol 2026-07-28). Each sink
    /// filters the notifications its client asked for.
    listeners: Mutex<Vec<rmcp::service::SubscriptionSink>>,
}

impl PmpServer {
    pub fn new(repo: Arc<dyn Repository>) -> Self {
        Self {
            repo,
            timeout: DEFAULT_MCP_TIMEOUT,
            tool_router: Self::tool_router(),
            project_id: None,
            run_id: None,
            task_id: None,
            read_only: false,
            exports_dir: None,
            subscriptions: Mutex::new(HashSet::new()),
            listeners: Mutex::new(Vec::new()),
        }
    }

    /// Sets the directory where Markdown exports are written. The composition
    /// root injects the path resolved from `Paths`; the server never reads the
    /// environment.
    pub fn with_exports_dir(mut self, dir: PathBuf) -> Self {
        self.exports_dir = Some(dir);
        self
    }

    /// Uses `timeout` for every repository operation of this server. A zero
    /// timeout would fail every call, so it is ignored with a warning.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        if timeout.is_zero() {
            tracing::warn!("ignoring a zero MCP timeout");
            return self;
        }
        self.timeout = timeout;
        self
    }

    /// Every tool of the server, registered by domain module.
    fn tool_router() -> ToolRouter<Self> {
        Self::tool_router_projects()
            + Self::tool_router_versions()
            + Self::tool_router_tasks()
            + Self::tool_router_dependencies()
            + Self::tool_router_notes()
            + Self::tool_router_runs()
            + Self::tool_router_summaries()
            + Self::tool_router_stats()
    }

    fn is_subscribed(&self, uri: &str) -> bool {
        self.subscriptions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains(uri)
    }

    /// Tells the client that stored resources changed, then pushes the new
    /// content of the URIs it subscribed to.
    async fn notify_change(&self, peer: &Peer<RoleServer>, uris: Vec<String>) {
        let listeners = self
            .listeners
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if !listeners.is_empty() {
            // 2026-07-28 subscriptions receive their own stream of filtered
            // notifications; a sink silently drops what its client did not opt in to.
            for sink in listeners {
                let _ = sink.notify_resource_list_changed().await;
                for uri in &uris {
                    let _ = sink.notify_resource_updated(uri.clone()).await;
                }
            }
            return;
        }

        // Legacy sessions keep the peer-level notifications of older protocol
        // versions, which carry no subscription id.
        if let Err(error) = peer.notify_resource_list_changed().await {
            tracing::warn!(%error, "failed to send resources/list_changed");
        }
        for uri in uris {
            if !self.is_subscribed(&uri) {
                continue;
            }
            let notification = ResourceUpdatedNotificationParam::new(uri.clone());
            if let Err(error) = peer.notify_resource_updated(notification).await {
                tracing::warn!(%error, %uri, "failed to send resources/updated");
                break;
            }
        }
    }
}

#[prompt_handler]
#[tool_handler(router = self.tool_router)]
impl ServerHandler for PmpServer {
    async fn list_resources(
        &self,
        request: Option<rmcp::model::PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        self.list_resources_page(request.as_ref().and_then(|r| r.cursor.as_deref()))
            .await
    }

    async fn list_resource_templates(
        &self,
        request: Option<rmcp::model::PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        self.list_resource_templates_page(request.as_ref().and_then(|r| r.cursor.as_deref()))
            .await
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        self.read_resource(&request.uri)
            .await
            .map(ReadResourceResponse::Complete)
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        // The SDK intersects this with the capabilities advertised in
        // `get_info`, so accepting the whole request here means accepting
        // exactly what this server supports.
        Some(requested.clone())
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        let sink = context.sink().clone();
        let id = sink.id().clone();
        self.listeners
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(sink);
        context.cancelled().await;
        self.listeners
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|listener| listener.id() != &id);
        Ok(())
    }

    async fn subscribe(
        &self,
        request: SubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.ensure_subscribable(&request.uri).await?;
        self.subscriptions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(request.uri);
        Ok(())
    }

    async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.subscriptions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&request.uri);
        Ok(())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let tool = request.name.to_string();
        if self.read_only && access::is_mutating(&tool) {
            return Self::read_only_error(&tool).map(Into::into);
        }

        let arguments = request.arguments.clone();
        let ids = self.guard_scope(&tool, arguments.as_ref()).await?;
        let peer = context.peer.clone();
        let result = self
            .tool_router
            .call(ToolCallContext::new(self, request, context))
            .await;

        if let Ok(CallToolResponse::Complete(result)) = &result
            && result.is_error != Some(true)
            && access::changes_data(&tool)
        {
            self.notify_change(&peer, self.change_uris(&ids, arguments.as_ref()))
                .await;
        }
        result
    }

    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder()
            .enable_resources()
            .enable_tools()
            .enable_prompts()
            .enable_resources_list_changed()
            .enable_resources_subscribe()
            .build();
        capabilities.tools.as_mut().unwrap().list_changed = Some(false);
        capabilities.prompts.as_mut().unwrap().list_changed = Some(false);

        let mut instructions = String::from(
            "Personal project manager for the user's projects, tasks and productivity.\n\n\
Expected workflow for keeping task state in sync with real work:\n\
1. Find the task with list_tasks (filter by version_id, status or priority).\n\
2. Check blockers with get_task_dependencies; a task with incomplete dependencies cannot be marked done.\n\
3. When you start a task, call update_task_status with in_progress.\n\
4. Record progress, decisions and context as you go with add_task_note.\n\
5. When the user asks to finish their work, call update_task_status with done. PMP itself moves ACP-implemented tasks to in_review when an agent turn finishes successfully; an injected server rejects done for its own task with completion_requires_user.\n\n\
Only change status for tasks you are actually working on. Use create_task only when the user asks for a new task.",
        );
        if let Some(project_id) = self.project_id {
            instructions.push_str(&format!(
                "\n\nThis server is restricted to project #{project_id}: every other \
                 project, version, task, note and summary is out of scope."
            ));
        }
        if self.read_only {
            instructions.push_str(
                "\n\nThis server is read-only: mutating tools are hidden and rejected. \
                 Use the read tools to inspect the project.",
            );
        }

        ServerConfig::new(capabilities).with_instructions(instructions)
    }
}

pub async fn serve(
    args: &[String],
    repo: Arc<dyn Repository>,
    timeout: Duration,
    exports_dir: PathBuf,
) -> Result<()> {
    let options = match crate::mcp::cli::parse_args(args) {
        Ok(crate::mcp::cli::Command::Help) => {
            println!("{}", crate::mcp::cli::HELP);
            return Ok(());
        }
        Ok(crate::mcp::cli::Command::Serve(options)) => options,
        Err(error) => {
            eprintln!("error: {error}\n\n{}", crate::mcp::cli::HELP);
            std::process::exit(2);
        }
    };

    if let Some(project_id) = options.project_id {
        match repo.get_project(project_id) {
            Ok(_) => {}
            Err(crate::domain::error::AppError::NotFound) => {
                eprintln!("error: project #{project_id} not found");
                std::process::exit(2);
            }
            Err(error) => return Err(anyhow::anyhow!("{error}")),
        }
    }

    let server = PmpServer::new(repo)
        .with_timeout(timeout)
        .with_exports_dir(exports_dir)
        .with_options(options);
    let service = rmcp::service::serve_server(server, rmcp::transport::io::stdio()).await?;
    eprintln!("[pmp] MCP server listening on stdio");
    service.waiting().await?;
    Ok(())
}
