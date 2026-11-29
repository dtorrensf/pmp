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
//! The command exits non-zero for failures and cancellations, and also for
//! usage and preflight errors, so a script never mistakes a refused run for a
//! successful one.

use std::io::{self, Write};
use std::path::Path;

use serde_json::{Value, json};
use tokio::sync::mpsc::unbounded_channel;

use crate::acp::profiles;
use crate::acp::{Decision, SessionUpdate};
use crate::application::runs::{self, PreparedRun};
use crate::config::Config;
use crate::db::repository::Repository;
use crate::db::sqlite::SqliteRepository;
use crate::domain::agent_run::AgentRunStatus;
use crate::domain::error::AppError;
use crate::paths::Paths;
use crate::tui::events::{AgentFinished, PermissionAsk, TuiEvent};
use crate::tui::sessions::AgentSessions;

/// Help printed by `pmp task`, `pmp task -h` and unknown subcommands.
pub const HELP: &str = include_str!("task_cli/help.txt");

/// One `pmp task run` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub task_id: i64,
    pub agent: String,
    pub json: bool,
    pub allow_permissions: bool,
}

/// What the command line asked for before any file or store is opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    Help,
    Run(Options),
}

/// Parses the arguments after `pmp task`.
///
/// Accepts `--agent value` and `--agent=value`, exactly one positional task id,
/// and rejects duplicate or unknown options before anything is launched.
pub fn parse_args(args: &[String]) -> Result<Invocation, String> {
    match args.first().map(String::as_str) {
        None | Some("-h" | "--help" | "help") => return Ok(Invocation::Help),
        Some("run") => {}
        Some(other) => return Err(format!("unknown task command '{other}'")),
    }

    let mut task_id = None;
    let mut agent = None;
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
        json,
        allow_permissions,
    }))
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
    let options = match invocation {
        Invocation::Help => {
            print!("{HELP}");
            return 0;
        }
        Invocation::Run(options) => options,
    };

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
    execute(repo, config, &paths.data_dir, options, &mut out, &mut err).await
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
    let profile = config
        .agents
        .get(&options.agent)
        .cloned()
        .expect("prepare_run resolved the profile");

    let (sender, mut receiver) = unbounded_channel();
    let mut sessions = AgentSessions::new(sender)
        .with_runs_dir(data_dir.join("runs"))
        .with_mcp_data_dir(data_dir.to_path_buf());

    let session = match sessions
        .start_task(&options.agent, &profile, &prepared, repo.clone())
        .await
    {
        Ok(session) => session,
        Err(error) => {
            report_error(out, err, options.json, &error);
            sessions.cancel_all().await;
            return 1;
        }
    };
    report_start(
        out,
        options.json,
        &prepared,
        &options.agent,
        session.as_str(),
    );

    let signal = tokio::signal::ctrl_c();
    tokio::pin!(signal);
    let mut signals_available = true;
    let mut cancel_requested = false;
    let mut finished: Option<AgentFinished> = None;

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
                    // The channel carries only agent events in this mode.
                    Some(TuiEvent::Tick | TuiEvent::Input(_) | TuiEvent::Update(_)) => {}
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

    let finished = finished.expect("the loop only ends with a finished run");
    let status = finish_run(
        repo.as_ref(),
        &finished,
        cancel_requested,
        out,
        err,
        options.json,
    );
    if let Some(client) = sessions.remove(&finished.session) {
        client.shutdown().await;
    }
    sessions.cancel_all().await;

    match status {
        Ok(AgentRunStatus::Finished) => 0,
        Ok(AgentRunStatus::Cancelled | AgentRunStatus::Failed) | Err(_) => 1,
        Ok(AgentRunStatus::Running) => {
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

/// Closes the persisted run with the same rules as the TUI, then reports it.
fn finish_run<W: Write, E: Write>(
    repo: &dyn Repository,
    finished: &AgentFinished,
    cancel_requested: bool,
    out: &mut W,
    err: &mut E,
    json: bool,
) -> Result<AgentRunStatus, AppError> {
    let (status, stop_reason) = runs::closing_status(&finished.outcome, cancel_requested);
    let summary = runs::closing_summary(&finished.agent, &finished.outcome, cancel_requested);
    let note = runs::closing_note(
        &finished.agent,
        &finished.outcome,
        &finished.transcript,
        cancel_requested,
    );
    if let Err(error) = runs::finish(
        repo,
        finished.run_id,
        status,
        stop_reason.as_deref(),
        &summary,
        &note,
    ) {
        report_error(out, err, json, &error);
        return Err(error);
    }
    report_finish(
        out,
        json,
        finished,
        status,
        stop_reason.as_deref(),
        &summary,
    );
    Ok(status)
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
    session: &str,
) {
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
                "session": session,
            }),
        );
    } else {
        let _ = writeln!(
            out,
            "pmp task run: task #{} \"{}\" with '{}'",
            prepared.task_id, prepared.task_name, agent
        );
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
    finished: &AgentFinished,
    status: AgentRunStatus,
    stop_reason: Option<&str>,
    summary: &str,
) {
    if json {
        emit(
            out,
            json!({
                "event": "finish",
                "task_id": finished.task_id,
                "run_id": finished.run_id,
                "status": status.as_str(),
                "stop_reason": stop_reason,
                "summary": summary,
            }),
        );
    } else {
        let _ = writeln!(out, "\n{summary}");
        let _ = writeln!(
            out,
            "run #{}: {} ({})",
            finished.run_id,
            status.as_str(),
            stop_reason.unwrap_or("no stop reason")
        );
        let _ = out.flush();
    }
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
