// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `pmp task`: run one task with an ACP agent without opening the TUI.
//!
//! This is the headless entry point to the same use case the interactive
//! implementation flow uses: [`runs::prepare`] validates the task and its
//! working directory, [`AgentSessions`] injects the project-scoped PMP MCP
//! server and runs the prompt, and [`runs::finish`] records the run and its
//! closing note. Progress is streamed as readable text or, with `--json`, as
//! one JSON object per line.
//!
//! A headless run has no one to answer permission dialogs, so it denies them by
//! default. `--allow-permissions` opts into answering every request with
//! "allow once"; it is deliberately explicit because it lets the agent modify
//! the workspace without review.
//!
//! Every run works in its own Git worktree (C22): `pmp task run` prints where
//! it is, `pmp task runs` lists the runs of a task and `pmp task cleanup`
//! removes a finished run's worktree, and optionally its branch, only with the
//! confirmation flags. Nothing is merged automatically.
//!
//! The command exits non-zero for failures and cancellations, and also for
//! usage and preflight errors, so a script never mistakes a refused run for a
//! successful one.

use std::io::{self, Write};
use std::path::Path;

use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;

use crate::acp::profiles;
use crate::acp::{Decision, SessionUpdate};
use crate::application::runs::{self, CleanupOptions, PreparedRun};
use crate::config::Config;
use crate::db::repository::Repository;
use crate::db::sqlite::SqliteRepository;
use crate::domain::agent_run::{AgentRun, AgentRunStatus, RunWorkspace};
use crate::domain::error::AppError;
use crate::paths::Paths;
use crate::tui::events::{AgentTurnFinished, PermissionAsk, TuiEvent};
use crate::tui::sessions::{AgentSessions, StartedRun};

/// Help printed by `pmp task`, `pmp task -h` and unknown subcommands.
pub const HELP: &str = include_str!("task_cli/help.txt");

/// One `pmp task run` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub task_id: i64,
    pub agent: String,
    /// Per-run model override, applied instead of the profile default (C21).
    pub model: Option<String>,
    pub json: bool,
    pub allow_permissions: bool,
}

/// `pmp task runs <task_id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunsOptions {
    pub task_id: i64,
    pub json: bool,
}

/// `pmp task cleanup <run_id>` with the confirmations the user gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupRequest {
    pub run_id: i64,
    pub options: CleanupOptions,
    pub json: bool,
}

/// What the command line asked for before any file or store is opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    Help,
    Run(Options),
    Runs(RunsOptions),
    Cleanup(CleanupRequest),
}

/// Parses the arguments after `pmp task`.
///
/// Accepts `--agent value` and `--agent=value`, exactly one positional task id,
/// and rejects duplicate or unknown options before anything is launched.
pub fn parse_args(args: &[String]) -> Result<Invocation, String> {
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => return Ok(Invocation::Help),
        Some("run") => {}
        Some("runs") => return parse_runs(&args[1..]),
        Some("cleanup") => return parse_cleanup(&args[1..]),
        Some(other) => return Err(format!("unknown task command '{other}'")),
    }

    let mut task_id = None;
    let mut agent = None;
    let mut model = None;
    let mut json = false;
    let mut allow_permissions = false;
    let mut rest = args[1..].iter();

    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "-h" | "--help" | "help" => return Ok(Invocation::Help),
            "--json" => json = true,
            "--allow-permissions" => allow_permissions = true,
            "--agent" => {
                let value = rest
                    .next()
                    .ok_or_else(|| "--agent needs a profile name".to_string())?;
                set_agent(&mut agent, value)?;
            }
            option if option.starts_with("--agent=") => {
                let value = option.trim_start_matches("--agent=");
                set_agent(&mut agent, value)?;
            }
            "--model" => {
                let value = rest
                    .next()
                    .ok_or_else(|| "--model needs a model id".to_string())?;
                set_model(&mut model, value)?;
            }
            option if option.starts_with("--model=") => {
                let value = option.trim_start_matches("--model=");
                set_model(&mut model, value)?;
            }
            option if option.starts_with('-') => {
                return Err(format!("unknown task run option '{option}'"));
            }
            value => {
                if task_id.is_some() {
                    return Err("task run takes exactly one task id".to_string());
                }
                let parsed = value
                    .parse::<i64>()
                    .map_err(|_| format!("'{value}' is not a task id"))?;
                if parsed <= 0 {
                    return Err("the task id must be a positive integer".to_string());
                }
                task_id = Some(parsed);
            }
        }
    }

    let task_id = task_id.ok_or_else(|| "missing task id".to_string())?;
    let agent = agent.ok_or_else(|| "--agent <profile> is required".to_string())?;
    Ok(Invocation::Run(Options {
        task_id,
        agent,
        model,
        json,
        allow_permissions,
    }))
}

/// Parses `pmp task runs <task_id> [--json]`.
fn parse_runs(args: &[String]) -> Result<Invocation, String> {
    let mut task_id = None;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" | "help" => return Ok(Invocation::Help),
            "--json" => json = true,
            option if option.starts_with('-') => {
                return Err(format!("unknown task runs option '{option}'"));
            }
            value => {
                if task_id.is_some() {
                    return Err("task runs takes exactly one task id".to_string());
                }
                task_id = Some(parse_id(value, "task")?);
            }
        }
    }
    let task_id = task_id.ok_or_else(|| "missing task id".to_string())?;
    Ok(Invocation::Runs(RunsOptions { task_id, json }))
}

/// Parses `pmp task cleanup <run_id> [--delete-branch] [--discard-changes]
/// [--discard-commits] [--json]`.
fn parse_cleanup(args: &[String]) -> Result<Invocation, String> {
    let mut run_id = None;
    let mut json = false;
    let mut options = CleanupOptions::default();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" | "help" => return Ok(Invocation::Help),
            "--json" => json = true,
            "--delete-branch" => options.delete_branch = true,
            "--discard-changes" => options.discard_changes = true,
            "--discard-commits" => options.discard_commits = true,
            option if option.starts_with('-') => {
                return Err(format!("unknown task cleanup option '{option}'"));
            }
            value => {
                if run_id.is_some() {
                    return Err("task cleanup takes exactly one run id".to_string());
                }
                run_id = Some(parse_id(value, "run")?);
            }
        }
    }
    let run_id = run_id.ok_or_else(|| "missing run id".to_string())?;
    if options.discard_commits && !options.delete_branch {
        return Err("--discard-commits only applies with --delete-branch".to_string());
    }
    Ok(Invocation::Cleanup(CleanupRequest {
        run_id,
        options,
        json,
    }))
}

fn parse_id(value: &str, what: &str) -> Result<i64, String> {
    let parsed = value
        .parse::<i64>()
        .map_err(|_| format!("'{value}' is not a {what} id"))?;
    if parsed <= 0 {
        return Err(format!("the {what} id must be a positive integer"));
    }
    Ok(parsed)
}

fn set_model(slot: &mut Option<String>, value: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err("--model can be given only once".to_string());
    }
    let value = value.trim();
    if value.is_empty() {
        return Err("--model needs a non-empty model id".to_string());
    }
    if value.chars().any(char::is_whitespace) {
        return Err("--model must be a single value, without spaces".to_string());
    }
    *slot = Some(value.to_string());
    Ok(())
}

fn set_agent(slot: &mut Option<String>, value: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err("--agent can be given only once".to_string());
    }
    let value = value.trim();
    if value.is_empty() {
        return Err("--agent needs a non-empty profile name".to_string());
    }
    *slot = Some(value.to_string());
    Ok(())
}

/// Production entry point: opens the store, runs the task and prints progress.
pub async fn run(config: &Config, args: &[String]) -> i32 {
    let invocation = match parse_args(args) {
        Ok(invocation) => invocation,
        Err(message) => {
            eprintln!("{message}\n\n{HELP}");
            return 2;
        }
    };
    if invocation == Invocation::Help {
        print!("{HELP}");
        return 0;
    }

    let paths = match Paths::discover() {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("pmp task: {error}");
            return 1;
        }
    };
    if let Err(error) = paths.ensure_data_dir() {
        eprintln!("pmp task: create data directory: {error}");
        return 1;
    }
    crate::logging::init(&config.logging, &paths.logs_dir);
    let repo = match SqliteRepository::open_with(&paths.db_path, config.database.busy) {
        Ok(repo) => std::sync::Arc::new(repo),
        Err(error) => {
            eprintln!("pmp task: {error}");
            return 1;
        }
    };

    let mut out = io::stdout().lock();
    let mut err = io::stderr().lock();
    match invocation {
        Invocation::Run(options) => {
            execute(repo, config, &paths.data_dir, options, &mut out, &mut err).await
        }
        Invocation::Runs(list) => list_runs(repo.as_ref(), &list, &mut out, &mut err),
        Invocation::Cleanup(request) => cleanup_run(repo.as_ref(), &request, &mut out, &mut err),
        Invocation::Help => 0,
    }
}

/// `pmp task runs`: every run of a task, newest first, with its workspace.
pub fn list_runs<W, E>(repo: &dyn Repository, list: &RunsOptions, out: &mut W, err: &mut E) -> i32
where
    W: Write,
    E: Write,
{
    let history = match runs::history(repo, list.task_id) {
        Ok(history) => history,
        Err(error) => {
            report_error(out, err, list.json, &error);
            return 2;
        }
    };
    for run in &history {
        report_run(out, list.json, run);
    }
    if !list.json && history.is_empty() {
        let _ = writeln!(out, "task #{} has no agent runs yet", list.task_id);
    }
    0
}

/// `pmp task cleanup`: removes the worktree of a finished run, and its branch
/// when asked. Exit code `3` means a confirmation flag is needed first.
pub fn cleanup_run<W, E>(
    repo: &dyn Repository,
    request: &CleanupRequest,
    out: &mut W,
    err: &mut E,
) -> i32
where
    W: Write,
    E: Write,
{
    match runs::cleanup(repo, request.run_id, request.options) {
        Ok(run) => {
            report_cleanup(out, request.json, &run);
            0
        }
        Err(error @ AppError::ConfirmationRequired { .. }) => {
            report_error(out, err, request.json, &error);
            let _ = writeln!(
                err,
                "pmp task: nothing was removed. Review the work with `git -C <repository> log` on the branch, then rerun with the confirmation flag shown above."
            );
            3
        }
        Err(error) => {
            report_error(out, err, request.json, &error);
            2
        }
    }
}

/// Runs one invocation against an explicit store and data directory. The
/// streams are injected so the command can be exercised without a terminal.
pub async fn execute<W, E>(
    repo: std::sync::Arc<dyn Repository>,
    config: &Config,
    data_dir: &Path,
    options: Options,
    out: &mut W,
    err: &mut E,
) -> i32
where
    W: Write,
    E: Write,
{
    let prepared = match prepare_run(repo.as_ref(), config, &options) {
        Ok(prepared) => prepared,
        Err(error) => {
            report_error(out, err, options.json, &error);
            return 2;
        }
    };
    let mut profile = config
        .agents
        .get(&options.agent)
        .cloned()
        .expect("prepare_run resolved the profile");
    if let Some(model) = &options.model {
        // A per-run override wins over the profile default; `start_task`
        // validates it against what the agent announces before any prompt.
        profile.model = Some(model.clone());
    }

    let (sender, mut receiver) = unbounded_channel();
    let mut sessions = AgentSessions::new(sender)
        .with_runs_dir(data_dir.join("runs"))
        .with_worktrees_dir(data_dir.join("worktrees"))
        .with_mcp_data_dir(data_dir.to_path_buf());

    let mut started = match sessions
        .start_task(&options.agent, &profile, &prepared, repo.clone())
        .await
    {
        Ok(started) => started,
        Err(error) => {
            report_error(out, err, options.json, &error);
            sessions.cancel_all().await;
            return 1;
        }
    };
    let session = started.session.clone();
    // A headless run has no picker: when the agent announces models and no
    // default or --model was given, keep the agent's current one and record it
    // before the first prompt.
    if started.model_picker.is_some() {
        match sessions.apply_model(&session, None).await {
            Ok(model) => started.model = model,
            Err(error) => {
                report_error(out, err, options.json, &error);
                sessions.close(&session).await;
                sessions.cancel_all().await;
                return 1;
            }
        }
        if let Err(error) = sessions.begin_prompt(&session) {
            report_error(out, err, options.json, &error);
            sessions.close(&session).await;
            sessions.cancel_all().await;
            return 1;
        }
    }
    report_start(out, options.json, &prepared, &options.agent, &started);

    let signal = tokio::signal::ctrl_c();
    tokio::pin!(signal);
    let mut signals_available = true;
    let mut cancel_requested = false;
    let mut finished: Option<AgentTurnFinished> = None;

    while finished.is_none() {
        tokio::select! {
            result = &mut signal, if !cancel_requested && signals_available => {
                match result {
                    Ok(()) => {
                        cancel_requested = true;
                        report_cancelling(out, options.json, session.as_str());
                        if let Err(error) = sessions.cancel(&session).await {
                            report_error(out, err, options.json, &error);
                        }
                    }
                    Err(error) => {
                        signals_available = false;
                        tracing::warn!(%error, "cannot listen for Ctrl+C");
                    }
                }
            }
            event = receiver.recv() => {
                match event {
                    Some(TuiEvent::Agent(agent)) => {
                        report_update(out, options.json, &agent.event);
                    }
                    Some(TuiEvent::Permission(ask)) => {
                        answer_permission(out, options.json, &ask, options.allow_permissions);
                    }
                    Some(TuiEvent::AgentFinished(agent)) => {
                        finished = Some(*agent);
                    }
                    Some(TuiEvent::AgentTurnStarted(_)) => {}
                    // The channel carries only agent events in this mode.
                    Some(
                        TuiEvent::Tick
                        | TuiEvent::Input(_)
                        | TuiEvent::Update(_)
                        | TuiEvent::Assistant(_),
                    ) => {}
                    None => {
                        let error = AppError::AgentFailed(
                            "the agent session ended without a result".to_string(),
                        );
                        report_error(out, err, options.json, &error);
                        sessions.cancel_all().await;
                        return 1;
                    }
                }
            }
        }
    }

    let finished = finished.expect("the loop only ends with a finished turn");
    // A headless run is single-turn: closing the session finishes its run and
    // writes the closing note exactly once.
    let closed = sessions.close(&finished.session).await;
    sessions.cancel_all().await;
    let Some(closed) = closed else {
        let error = AppError::Internal;
        report_error(out, err, options.json, &error);
        return 1;
    };
    tracing::debug!(
        cancel_requested,
        turns = closed.turns,
        "closing the headless agent session"
    );
    report_finish(out, options.json, &finished, &closed, &started.workspace);

    match closed.status {
        AgentRunStatus::Finished => 0,
        AgentRunStatus::Cancelled | AgentRunStatus::Failed => 1,
        AgentRunStatus::Running => {
            report_error(out, err, options.json, &AppError::Internal);
            1
        }
    }
}

/// Validates the task and resolves the requested profile before launching.
fn prepare_run(
    repo: &dyn Repository,
    config: &Config,
    options: &Options,
) -> Result<PreparedRun, AppError> {
    let _profile = profiles::resolve(config, &options.agent)?;
    runs::prepare(repo, options.task_id)
}

fn answer_permission<W: Write>(out: &mut W, json: bool, ask: &PermissionAsk, allow: bool) {
    let decision = if allow {
        Decision::AllowOnce
    } else {
        Decision::Deny
    };
    let label = if allow { "allowed" } else { "denied" };
    ask.reply.send(Some(decision));
    if json {
        emit(
            out,
            json!({
                "event": "permission",
                "session": ask.session.as_str(),
                "tool_kind": ask.request.tool_kind,
                "title": ask.request.title,
                "decision": label,
            }),
        );
    } else {
        let _ = writeln!(
            out,
            "\n[permission] {} \"{}\": {label}",
            ask.request.tool_kind, ask.request.title
        );
        let _ = out.flush();
    }
}

fn report_start<W: Write>(
    out: &mut W,
    json: bool,
    prepared: &PreparedRun,
    agent: &str,
    started: &StartedRun,
) {
    let workspace = &started.workspace;
    if json {
        emit(
            out,
            json!({
                "event": "start",
                "task_id": prepared.task_id,
                "task": prepared.task_name,
                "project_id": prepared.project_id,
                "version_id": prepared.version_id,
                "agent": agent,
                "session": started.session.as_str(),
                "run_id": started.run_id,
                "model": started.model,
                "workspace": workspace_json(workspace),
            }),
        );
    } else {
        let _ = writeln!(
            out,
            "pmp task run: task #{} \"{}\" with '{}' (run #{})",
            prepared.task_id, prepared.task_name, agent, started.run_id
        );
        let _ = writeln!(
            out,
            "workspace: {} (branch {}, base {})",
            workspace.path,
            workspace.branch,
            short_sha(&workspace.base_commit)
        );
        if let Some(model) = &started.model {
            let _ = writeln!(out, "model: {model}");
        }
        let _ = out.flush();
    }
}

fn report_cancelling<W: Write>(out: &mut W, json: bool, session: &str) {
    if json {
        emit(out, json!({"event": "cancelling", "session": session}));
    } else {
        let _ = writeln!(out, "\ncancelling the turn; waiting for the agent to stop");
        let _ = out.flush();
    }
}

fn report_update<W: Write>(out: &mut W, json: bool, event: &crate::acp::AcpEvent) {
    let crate::acp::AcpEvent::Update(notification) = event else {
        return;
    };
    let update = &notification.update;
    if let Some(text) = notification.text() {
        if json {
            emit(
                out,
                json!({
                    "event": "update",
                    "session": notification.session_id.as_str(),
                    "kind": update.kind(),
                    "text": text,
                }),
            );
        } else {
            let _ = write!(out, "{text}");
            let _ = out.flush();
        }
        return;
    }
    match update {
        SessionUpdate::Plan { entries } => {
            if json {
                let steps: Vec<Value> = entries
                    .iter()
                    .map(|entry| {
                        json!({
                            "content": entry.content,
                            "priority": entry.priority,
                            "status": entry.status,
                        })
                    })
                    .collect();
                emit(
                    out,
                    json!({
                        "event": "plan",
                        "session": notification.session_id.as_str(),
                        "steps": steps,
                    }),
                );
            } else {
                let _ = writeln!(out, "\n[plan] {} step(s)", entries.len());
            }
        }
        SessionUpdate::ToolCall {
            tool_call_id,
            title,
            kind,
            status,
            ..
        }
        | SessionUpdate::ToolCallUpdate {
            tool_call_id,
            title,
            kind,
            status,
            ..
        } => {
            if json {
                emit(
                    out,
                    json!({
                        "event": "tool",
                        "session": notification.session_id.as_str(),
                        "tool_call_id": tool_call_id,
                        "title": title,
                        "kind": kind.as_ref().map(ToString::to_string),
                        "status": status.as_ref().map(ToString::to_string),
                    }),
                );
            } else {
                let _ = writeln!(
                    out,
                    "\n[tool] {} ({})",
                    title.as_deref().unwrap_or(tool_call_id),
                    status
                        .as_ref()
                        .map_or_else(|| "pending".to_string(), ToString::to_string)
                );
            }
        }
        _ => {}
    }
}

fn report_finish<W: Write>(
    out: &mut W,
    json: bool,
    finished: &AgentTurnFinished,
    closed: &crate::tui::events::AgentSessionClosed,
    workspace: &RunWorkspace,
) {
    if json {
        emit(
            out,
            json!({
                "event": "finish",
                "task_id": finished.task_id,
                "run_id": finished.run_id,
                "status": closed.status.as_str(),
                "stop_reason": finished.outcome.stop_reason(),
                "summary": closed.summary,
                "turns": closed.turns,
                "workspace": workspace_json(workspace),
            }),
        );
    } else {
        let _ = writeln!(out, "\n{}", closed.summary);
        let _ = writeln!(
            out,
            "run #{}: {} ({} turn{})",
            finished.run_id,
            closed.status.as_str(),
            closed.turns,
            if closed.turns == 1 { "" } else { "s" }
        );
        let _ = writeln!(
            out,
            "work kept for review on branch {} in {}",
            workspace.branch, workspace.path
        );
        let _ = writeln!(
            out,
            "review: git -C {} log {}..{}",
            workspace.repository_path,
            short_sha(&workspace.base_commit),
            workspace.branch
        );
        let _ = writeln!(out, "clean up: pmp task cleanup {}", finished.run_id);
        let _ = out.flush();
    }
}

/// One run of `pmp task runs`: status, agent and workspace on a few lines.
fn report_run<W: Write>(out: &mut W, json: bool, run: &AgentRun) {
    if json {
        emit(
            out,
            json!({
                "event": "run",
                "run_id": run.id,
                "task_id": run.task_id,
                "status": run.status.as_str(),
                "agent": run.agent_profile,
                "started_at": run.started_at,
                "finished_at": run.finished_at,
                "summary": run.summary,
                "workspace": run.workspace.as_ref().map(workspace_json),
            }),
        );
        return;
    }
    let _ = writeln!(
        out,
        "run #{} {} {} {}",
        run.id.unwrap_or_default(),
        run.status.as_str(),
        run.agent_profile,
        run.started_at
    );
    match &run.workspace {
        Some(workspace) => {
            let _ = writeln!(
                out,
                "  workspace {} ({}), branch {}, base {}",
                workspace.path,
                workspace.state.as_str(),
                workspace.branch,
                short_sha(&workspace.base_commit)
            );
        }
        None => {
            let _ = writeln!(out, "  workspace none (run predates isolated worktrees)");
        }
    }
    let _ = out.flush();
}

/// Result of `pmp task cleanup`: what is still on disk and what was removed.
fn report_cleanup<W: Write>(out: &mut W, json: bool, run: &AgentRun) {
    let Some(workspace) = &run.workspace else {
        return;
    };
    if json {
        emit(
            out,
            json!({
                "event": "cleanup",
                "run_id": run.id,
                "state": workspace.state.as_str(),
                "branch": workspace.branch,
                "workspace": workspace_json(workspace),
            }),
        );
    } else {
        let _ = match workspace.state {
            crate::domain::agent_run::CleanupState::BranchRemoved => writeln!(
                out,
                "run #{}: worktree and branch {} removed",
                run.id.unwrap_or_default(),
                workspace.branch
            ),
            _ => writeln!(
                out,
                "run #{}: worktree removed; branch {} kept with the agent's commits",
                run.id.unwrap_or_default(),
                workspace.branch
            ),
        };
        let _ = out.flush();
    }
}

fn workspace_json(workspace: &RunWorkspace) -> Value {
    json!({
        "repository_path": workspace.repository_path,
        "path": workspace.path,
        "branch": workspace.branch,
        "base_commit": workspace.base_commit,
        "cleanup_state": workspace.state.as_str(),
    })
}

/// The first seven characters of a commit id, enough to read it in a terminal.
fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

fn report_error<W: Write, E: Write>(out: &mut W, err: &mut E, json: bool, error: &AppError) {
    if json {
        emit(
            out,
            json!({
                "event": "error",
                "code": error.code().as_str(),
                "message": error.user_message(),
            }),
        );
    } else {
        let _ = writeln!(err, "pmp task: {}", error.user_message());
    }
}

fn emit<W: Write>(out: &mut W, value: Value) {
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

#[cfg(test)]
mod tests;
