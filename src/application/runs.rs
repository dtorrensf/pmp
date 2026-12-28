// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Sending a task to an ACP agent: validation, prompt and closing note.
//!
//! The TUI and, from C8, the headless CLI share this use case. It owns the
//! rules that must hold *before* an agent is launched and the note that is
//! written *after* the turn ends; the ACP transport itself stays in
//! [`crate::acp`], so this module never talks to a subprocess.
//!
//! Since C22 every run works in its own Git worktree (see [`crate::workspace`]).
//! The worktree is provisioned here, kept after the run ends for review and
//! removed only by the explicit [`cleanup`] action.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::AgentProfile;
use crate::db::repository::Repository;
use crate::domain::agent_run::{AgentRun, AgentRunStatus, CleanupState, RunOutcome};
use crate::domain::error::AppError;
use crate::domain::task::{Status, Task, TaskNote};
use crate::workspace::{self, Workspace};

use super::dependencies;
use super::fenced::last_fenced_block;
use super::notes;
use super::prompts;
use super::records;
use super::tasks;

/// Everything the TUI and the CLI need to launch one implementation run.
///
/// It is produced only after the task and the project pass every check, so a
/// caller never launches an agent for work that cannot start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedRun {
    pub task_id: i64,
    pub task_name: String,
    pub project_id: i64,
    pub version_id: i64,
    /// Existing absolute directory of the project, as configured.
    pub working_dir: PathBuf,
    /// Top level of the Git checkout the run branches from. Verified clean
    /// and committed by [`prepare`].
    pub checkout: PathBuf,
    /// The shared M7 implementation prompt.
    pub prompt: String,
}

/// Validates and prepares a run for `task_id`.
///
/// The task must not be done, every dependency must be done and the project
/// must have an existing `working_dir` inside a Git repository whose checkout
/// is clean and has at least one commit. The prompt comes from
/// [`prompts::implement_task`], the same template the MCP `implement-task`
/// prompt renders, so both transports send identical instructions.
pub fn prepare(repo: &dyn Repository, task_id: i64) -> Result<PreparedRun, AppError> {
    let detail = records::task_detail(repo, task_id)?;
    if detail.task.status == Status::Done {
        return Err(AppError::Validation(format!(
            "task #{task_id} is already done; reopen it before sending it to an agent"
        )));
    }

    let dependencies = dependencies::view(repo, task_id)?;
    let blockers: Vec<i64> = dependencies
        .blocked_by
        .iter()
        .filter(|blocker| blocker.status != Status::Done)
        .map(|blocker| blocker.id)
        .collect();
    if !blockers.is_empty() {
        let ids = blockers
            .iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(AppError::DependencyBlocked {
            message: format!("task #{task_id} has incomplete dependencies: {ids}"),
            blockers,
        });
    }

    let project = repo.get_project(detail.task.project_id)?;
    let working_dir = project.working_dir.clone().ok_or_else(|| {
        AppError::Validation(format!(
            "project '{}' has no working directory; set one before launching an agent",
            project.name
        ))
    })?;
    let working_dir = PathBuf::from(working_dir);
    if !working_dir.is_dir() {
        return Err(AppError::Validation(format!(
            "working directory '{}' does not exist or is not a directory",
            working_dir.display()
        )));
    }

    let checkout = workspace::check_ready(&working_dir)?;

    Ok(PreparedRun {
        task_id,
        task_name: detail.task.name.clone(),
        project_id: detail.task.project_id,
        version_id: detail.task.version_id,
        working_dir,
        checkout,
        prompt: prompts::implement_task(&detail, &dependencies),
    })
}

/// Everything needed to reopen a closed agent session over its retained
/// worktree. Unlike [`PreparedRun`], it carries no implementation prompt and
/// does not validate dependencies: the task is not being launched again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedResume {
    pub run_id: i64,
    pub task_id: i64,
    pub task_name: String,
    pub project_id: i64,
    pub version_id: i64,
    /// Profile name recorded in `agent_runs.agent_profile`.
    pub agent: String,
    /// Resolved profile from the current configuration.
    pub profile: AgentProfile,
    /// ACP session id stored when the run was created.
    pub session_id: String,
    /// Existing directory of the retained worktree.
    pub workspace: PathBuf,
    /// Effective model the session used, when one was recorded.
    pub model: Option<String>,
    /// Transcript already linked to the run, when it was written.
    pub transcript_path: Option<PathBuf>,
}

/// Validates and prepares reopening a terminal run over its retained worktree.
///
/// The run must exist, be terminal (`finished`, `failed` or `cancelled`), have
/// a real ACP session id (never `unstarted`), keep `cleanup_state = retained`
/// and still have its worktree directory on disk. The task must exist and not
/// be `done`, and the profile recorded in the run must still be configured.
/// Dependencies and the implementation prompt are not checked because no new
/// task launch is performed.
pub fn prepare_resume(
    repo: &dyn Repository,
    run_id: i64,
    profiles: &BTreeMap<String, AgentProfile>,
) -> Result<PreparedResume, AppError> {
    let run = repo.get_agent_run(run_id)?;
    if !run.status.is_terminal() {
        return Err(AppError::Validation(format!(
            "run #{run_id} is still running; close its session before reopening it"
        )));
    }
    if run.session_id.trim().is_empty() || run.session_id == UNSTARTED_SESSION {
        return Err(AppError::Validation(format!(
            "run #{run_id} has no reopened agent session: its session id is unstarted"
        )));
    }
    let workspace = run.workspace.as_ref().ok_or_else(|| {
        AppError::Validation(format!("run #{run_id} has no retained worktree to reopen"))
    })?;
    if workspace.state != CleanupState::Retained {
        return Err(AppError::Validation(format!(
            "run #{run_id} has no retained worktree to reopen (state: {})",
            workspace.state.as_str()
        )));
    }
    let worktree = PathBuf::from(&workspace.path);
    if !worktree.is_dir() {
        return Err(AppError::Validation(format!(
            "the worktree of run #{run_id} no longer exists at '{}'",
            worktree.display()
        )));
    }
    let task = repo.get_task(run.task_id)?;
    if task.status == Status::Done {
        return Err(AppError::Validation(format!(
            "task #{} is already done; reopen it before reopening its agent run",
            task.id.unwrap_or(run.task_id)
        )));
    }
    let agent = run.agent_profile.trim();
    if agent.is_empty() {
        return Err(AppError::Validation(format!(
            "run #{run_id} has no saved agent profile to reopen"
        )));
    }
    let Some(profile) = profiles.get(agent).cloned() else {
        return Err(AppError::Validation(format!(
            "the agent profile '{agent}' of run #{run_id} is not configured; add [agents.{agent}] to config.toml or restore the profile"
        )));
    };
    Ok(PreparedResume {
        run_id,
        task_id: run.task_id,
        task_name: task.name,
        project_id: task.project_id,
        version_id: task.version_id,
        agent: agent.to_string(),
        profile,
        session_id: run.session_id,
        workspace: worktree,
        model: run.model,
        transcript_path: run.transcript_path.map(PathBuf::from),
    })
}

/// Reopens the persisted row of a retained terminal run for its first new
/// follow-up. The task validation, the `in_progress` transition and the row
/// activation happen atomically; a done task leaves the row terminal and
/// retained, and no note is written.
pub fn reopen(repo: &dyn Repository, run_id: i64) -> Result<AgentRun, AppError> {
    repo.reopen_agent_run(run_id)
}

/// Creates the isolated worktree of run `run_id` and stores its metadata.
///
/// The caller has already begun the run row, so the id is unique. When the
/// metadata cannot be stored the new worktree is removed again.
pub fn provision(
    repo: &dyn Repository,
    run_id: i64,
    prepared: &PreparedRun,
    worktrees_dir: &Path,
) -> Result<Workspace, AppError> {
    let workspace = workspace::create(&prepared.checkout, worktrees_dir, prepared.task_id, run_id)?;
    if let Err(error) = repo.attach_agent_run_workspace(run_id, &workspace.record()) {
        let _ = workspace::release_if_pristine(
            &workspace.repository_path,
            &workspace.path,
            &workspace.branch,
            &workspace.base_commit,
        );
        return Err(error);
    }
    Ok(workspace)
}

/// Records that the agent session of `run_id` exists.
pub fn attach_session(repo: &dyn Repository, run_id: i64, session: &str) -> Result<(), AppError> {
    repo.set_agent_run_session(run_id, session)
}

/// Records the effective model of a run (C21). `None` clears it when the agent
/// announced no model selector.
pub fn attach_model(
    repo: &dyn Repository,
    run_id: i64,
    model: Option<&str>,
) -> Result<(), AppError> {
    repo.set_agent_run_model(run_id, model)
}

/// Closes a run that could not start, with the actionable reason. Its
/// workspace is released when nothing was done in it, and kept otherwise.
pub fn fail_run(
    repo: &dyn Repository,
    run_id: i64,
    agent: &str,
    message: &str,
) -> Result<AgentRun, AppError> {
    let outcome = RunOutcome::failed(message);
    let summary = closing_summary(agent, &outcome, false);
    let note = closing_note(agent, &outcome, "", false, run_id, None);
    let run = repo.finish_agent_run(run_id, AgentRunStatus::Failed, None, &summary, &note)?;
    release_workspace(repo, &run)
}

/// Removes the worktree and branch of a finished run when they hold no work.
/// Used for launch failures only: a run that did any work keeps its branch.
fn release_workspace(repo: &dyn Repository, run: &AgentRun) -> Result<AgentRun, AppError> {
    let Some(workspace) = run.workspace.as_ref() else {
        return Ok(run.clone());
    };
    if workspace.state != CleanupState::Retained {
        return Ok(run.clone());
    }
    let released = workspace::release_if_pristine(
        Path::new(&workspace.repository_path),
        Path::new(&workspace.path),
        &workspace.branch,
        &workspace.base_commit,
    );
    match released {
        Ok(true) => {
            repo.set_agent_run_cleanup_state(
                run.id.unwrap_or_default(),
                CleanupState::BranchRemoved,
            )?;
            repo.get_agent_run(run.id.unwrap_or_default())
        }
        Ok(false) => Ok(run.clone()),
        Err(error) => {
            tracing::warn!(%error, run = run.id.unwrap_or_default(), "cannot release an unused agent worktree");
            Ok(run.clone())
        }
    }
}

/// What the explicit cleanup of a run may remove. Every flag is a confirmation
/// the user gave; without it the cleanup stops before changing anything.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanupOptions {
    /// Also delete the branch, not only the worktree.
    pub delete_branch: bool,
    /// Drop uncommitted changes in the worktree.
    pub discard_changes: bool,
    /// Delete the branch even with commits the checkout does not contain.
    pub discard_commits: bool,
}

/// Removes the worktree of a finished run and, when asked, its branch.
///
/// Nothing is merged. Uncommitted changes need `discard_changes`, and a branch
/// with commits outside the checkout needs `discard_commits`; otherwise the
/// call returns `confirmation_required` and the run is left as it was. A run
/// still in progress cannot be cleaned up.
pub fn cleanup(
    repo: &dyn Repository,
    run_id: i64,
    options: CleanupOptions,
) -> Result<AgentRun, AppError> {
    let run = repo.get_agent_run(run_id)?;
    let Some(workspace) = run.workspace.clone() else {
        return Err(AppError::Validation(format!(
            "run #{run_id} has no isolated worktree to clean up"
        )));
    };
    if run.status == AgentRunStatus::Running {
        return Err(AppError::Validation(format!(
            "run #{run_id} is still running; cancel it before cleaning up its worktree"
        )));
    }
    let worktree_left = workspace.state.has_worktree();
    if workspace.state == CleanupState::BranchRemoved
        || (workspace.state == CleanupState::Removed && !options.delete_branch)
    {
        return Ok(run);
    }
    let root = PathBuf::from(&workspace.repository_path);
    let path = PathBuf::from(&workspace.path);

    if worktree_left
        && path.exists()
        && !options.discard_changes
        && workspace::has_uncommitted_changes(&path)?
    {
        return Err(AppError::ConfirmationRequired {
            message: format!(
                "the worktree of run #{run_id} has uncommitted changes that would be lost. Confirm to discard them and remove it."
            ),
            blockers: Vec::new(),
        });
    }
    if worktree_left {
        workspace::remove_worktree(&root, &path, options.discard_changes)?;
        repo.set_agent_run_cleanup_state(run_id, CleanupState::Removed)?;
    }
    if options.delete_branch {
        workspace::delete_branch(&root, &workspace.branch, options.discard_commits)?;
        repo.set_agent_run_cleanup_state(run_id, CleanupState::BranchRemoved)?;
    }
    repo.get_agent_run(run_id)
}

/// Moves the task to `InProgress` right before a prompt is sent.
///
/// Todos, tasks already working and tasks awaiting review all start working,
/// so a follow-up on an `InReview` task reopens it while the agent runs. A
/// done task is refused: `prepare` rejects it, and doing it here too keeps the
/// rule true even if a caller skipped the preparation.
pub fn mark_started(repo: &dyn Repository, task_id: i64) -> Result<Task, AppError> {
    let task = repo.get_task(task_id)?;
    match task.status {
        Status::InProgress => Ok(task),
        Status::Todo | Status::InReview => tasks::set_status(repo, task_id, Status::InProgress),
        Status::Done => Err(AppError::Validation(format!(
            "task #{task_id} is already done; reopen it before sending it to an agent"
        ))),
    }
}

/// Moves a task from `InProgress` to `InReview` after a successful agent turn.
///
/// A failed or cancelled turn never calls this, and other task states are
/// left untouched: the agent's turn only advances work it was implementing.
pub fn mark_in_review(repo: &dyn Repository, task_id: i64) -> Result<Task, AppError> {
    let task = repo.get_task(task_id)?;
    if task.status == Status::InProgress {
        tasks::set_status(repo, task_id, Status::InReview)
    } else {
        Ok(task)
    }
}

/// Starts the persisted history entry for a run that is about to send its
/// prompt. The task must exist; the repository stores it as `running`.
pub fn begin(
    repo: &dyn Repository,
    task_id: i64,
    agent_profile: &str,
    session_id: &str,
) -> Result<AgentRun, AppError> {
    repo.begin_agent_run(task_id, agent_profile, session_id)
}

/// Links a run to the JSONL file that holds its streamed updates.
pub fn attach_transcript(
    repo: &dyn Repository,
    run_id: i64,
    transcript_path: &str,
) -> Result<(), AppError> {
    repo.set_agent_run_transcript(run_id, transcript_path)
}

/// Closes a run with its final status and records the closing note on the task
/// in the same repository transaction. A run that already ended is returned
/// unchanged, so retrying is safe and never duplicates the note.
pub fn finish(
    repo: &dyn Repository,
    run_id: i64,
    status: AgentRunStatus,
    stop_reason: Option<&str>,
    summary: &str,
    note: &str,
) -> Result<AgentRun, AppError> {
    let run = repo.finish_agent_run(run_id, status, stop_reason, summary, note)?;
    // A successfully finished run leaves its task awaiting user review. Failed
    // and cancelled runs keep the task in progress. Calling this twice is
    // harmless because `mark_in_review` only moves `InProgress`.
    if run.status == AgentRunStatus::Finished {
        mark_in_review(repo, run.task_id)?;
    }
    Ok(run)
}

/// Every run of a task, newest first. The task must exist, so a typo returns
/// `not_found` instead of an empty history.
pub fn history(repo: &dyn Repository, task_id: i64) -> Result<Vec<AgentRun>, AppError> {
    repo.get_task(task_id)?;
    repo.list_agent_runs(task_id)
}

/// One-line outcome stored in `agent_runs.summary`.
///
/// Shared by the TUI and `pmp task run`, so both record the same wording and
/// neither duplicates the closing rules.
pub fn closing_summary(agent: &str, outcome: &RunOutcome, cancel_requested: bool) -> String {
    match outcome {
        RunOutcome::Finished(_) if cancel_requested || outcome.is_cancelled() => {
            format!("Agent run cancelled with {agent}.")
        }
        RunOutcome::Finished(stop_reason) => {
            format!("Agent run finished with {agent} ({stop_reason}).")
        }
        RunOutcome::Failed(message) => format!("Agent run failed with {agent}: {message}"),
    }
}

/// Final status and stop reason stored for a turn.
pub fn closing_status(
    outcome: &RunOutcome,
    cancel_requested: bool,
) -> (AgentRunStatus, Option<String>) {
    match outcome {
        RunOutcome::Finished(stop_reason) if cancel_requested || outcome.is_cancelled() => {
            (AgentRunStatus::Cancelled, Some(stop_reason.clone()))
        }
        RunOutcome::Finished(stop_reason) => (AgentRunStatus::Finished, Some(stop_reason.clone())),
        RunOutcome::Failed(_) => (AgentRunStatus::Failed, None),
    }
}

/// Fence tag the implementation prompt asks the agent to use for its closing
/// summary. The block is parsed deterministically, never by another LLM call.
pub const SUMMARY_FENCE: &str = "pmp-summary";

/// The opening fence searched in the agent text.
const SUMMARY_OPEN: &str = "```pmp-summary";

/// Largest closing note, in bytes. The full detail stays in the transcript.
pub const MAX_NOTE_BYTES: usize = 2 * 1024;

/// At most this many changes are kept in the structured summary.
const MAX_CHANGES: usize = 5;

/// The note written when a turn ends.
///
/// The header names the agent and the stop reason and the reference points to
/// the run and its transcript. The body prefers the structured `pmp-summary`
/// block the prompt asks for, rendered under predictable headings; otherwise
/// the last paragraph the agent wrote is kept. Either way the note stays under
/// [`MAX_NOTE_BYTES`], cut on a UTF-8 boundary, so a long session never floods
/// the task history that the transcript already preserves in full.
pub fn closing_note(
    agent: &str,
    outcome: &RunOutcome,
    transcript: &str,
    cancel_requested: bool,
    run_id: i64,
    transcript_path: Option<&str>,
) -> String {
    let header = closing_summary(agent, outcome, cancel_requested);
    let reference = match transcript_path {
        Some(path) => format!("Run #{run_id} · transcript: {path}"),
        None => format!("Run #{run_id}"),
    };
    let Some(body) = summarize_output(transcript) else {
        return format!("{header}\n\n{reference}\n\nThe agent produced no output.");
    };
    let prefix = format!("{header}\n\n{reference}\n\n");
    let available = MAX_NOTE_BYTES.saturating_sub(prefix.len());
    let body = truncate_note(&body, available);
    format!("{prefix}{body}")
}

/// What the agent's structured closing summary holds.
#[derive(Debug, Default, PartialEq, Eq)]
struct Summary {
    result: String,
    changes: Vec<String>,
    verification: String,
    next: String,
}

/// Renders the compact body of a closing note, or `None` when the agent wrote
/// nothing at all.
fn summarize_output(transcript: &str) -> Option<String> {
    let text = transcript.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(summary) = parse_summary(text) {
        return Some(render_summary(&summary));
    }
    Some(render_fallback(text))
}

/// Parses the last ```` ```pmp-summary ```` block of the text. A missing or
/// malformed block returns `None` so the caller falls back to the last
/// paragraph; parsing never fails the run.
fn parse_summary(text: &str) -> Option<Summary> {
    let block = last_fenced_block(text, SUMMARY_FENCE)?;

    let mut summary = Summary::default();
    let mut field: Option<Field> = None;
    for raw in block.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((key, value)) = line.split_once(':')
            && let Some(next) = Field::parse(key)
        {
            field = Some(next);
            append_field(&mut summary, next, value.trim());
            continue;
        }
        match field {
            Some(Field::Result) => append_text(&mut summary.result, line),
            Some(Field::Verification) => append_text(&mut summary.verification, line),
            Some(Field::Next) => append_text(&mut summary.next, line),
            Some(Field::Changes) => {
                let bullet = line.trim_start_matches(['-', '*']).trim();
                if bullet.is_empty() {
                    continue;
                }
                if line.starts_with('-') || line.starts_with('*') {
                    summary.changes.push(bullet.to_string());
                } else if let Some(last) = summary.changes.last_mut() {
                    append_text(last, bullet);
                } else {
                    summary.changes.push(bullet.to_string());
                }
            }
            None => {}
        }
    }
    if summary == Summary::default() {
        None
    } else {
        Some(summary)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Result,
    Changes,
    Verification,
    Next,
}

impl Field {
    fn parse(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "result" | "resultado" | "summary" | "resumen" => Some(Self::Result),
            "changes" | "cambios" => Some(Self::Changes),
            "verification" | "verificación" | "verified" | "verificado" => {
                Some(Self::Verification)
            }
            "next" | "siguiente" | "pending" | "pendiente" | "blockers" | "bloqueos" => {
                Some(Self::Next)
            }
            _ => None,
        }
    }
}

fn append_field(summary: &mut Summary, field: Field, value: &str) {
    match field {
        Field::Result => append_text(&mut summary.result, value),
        Field::Changes => {
            if !value.is_empty() {
                let bullet = value.trim_start_matches(['-', '*']).trim();
                if !bullet.is_empty() {
                    summary.changes.push(bullet.to_string());
                }
            }
        }
        Field::Verification => append_text(&mut summary.verification, value),
        Field::Next => append_text(&mut summary.next, value),
    }
}

fn append_text(target: &mut String, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    if !target.is_empty() {
        target.push(' ');
    }
    target.push_str(text);
}

/// Renders a parsed summary under stable headings. Changes keep at most
/// [`MAX_CHANGES`] bullets; the rest is reported as a count.
fn render_summary(summary: &Summary) -> String {
    let mut out = String::new();
    if !summary.result.is_empty() {
        out.push_str("## Result\n\n");
        out.push_str(&summary.result);
        out.push_str("\n\n");
    }
    if !summary.changes.is_empty() {
        out.push_str("## Changes\n\n");
        for change in summary.changes.iter().take(MAX_CHANGES) {
            out.push_str("- ");
            out.push_str(change);
            out.push('\n');
        }
        if summary.changes.len() > MAX_CHANGES {
            out.push_str(&format!(
                "- (+{} more)\n",
                summary.changes.len() - MAX_CHANGES
            ));
        }
        out.push('\n');
    }
    if !summary.verification.is_empty() {
        out.push_str("## Verification\n\n");
        out.push_str(&summary.verification);
        out.push_str("\n\n");
    }
    if !summary.next.is_empty() {
        out.push_str("## Next\n\n");
        out.push_str(&summary.next);
        out.push('\n');
    }
    out.trim_end().to_string()
}

/// Bounded fallback used by agents that did not send the structured block:
/// the last paragraph of the conversation, without the marker or its opening
/// fence. A partial block still yields readable text instead of being lost.
fn render_fallback(text: &str) -> String {
    let body = match text.rfind(SUMMARY_OPEN) {
        Some(start) => &text[start + SUMMARY_OPEN.len()..],
        None => text,
    };
    let body = body.trim_matches(|character: char| character == '`' || character.is_whitespace());
    let paragraph = body
        .rsplit("\n\n")
        .find(|paragraph| !paragraph.trim().is_empty())
        .unwrap_or(body)
        .trim();
    if paragraph.is_empty() {
        return "The agent produced no output.".to_string();
    }
    format!("## Last message\n\n{paragraph}")
}

/// Cuts `text` to at most `max` bytes without splitting a UTF-8 character,
/// adding an ellipsis when something was dropped.
fn truncate_note(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let limit = max.saturating_sub('…'.len_utf8());
    let mut end = limit.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = text[..end].trim_end().to_string();
    out.push('…');
    out
}

/// Session id stored when an attempt fails before ACP creates a session.
pub const UNSTARTED_SESSION: &str = "unstarted";

/// Records an attempt that failed before it could send a prompt.
///
/// The history is useful for missing binaries and failed handshakes too: the
/// row has no ACP session (`session_id` is [`UNSTARTED_SESSION`]), but it keeps
/// the profile, the time and the actionable reason. The task status is not
/// touched because the run never started.
pub fn record_launch_failure(
    repo: &dyn Repository,
    task_id: i64,
    agent: &str,
    message: &str,
) -> Result<AgentRun, AppError> {
    let run = repo.begin_agent_run(task_id, agent, UNSTARTED_SESSION)?;
    let Some(run_id) = run.id else {
        return Err(AppError::Internal);
    };
    fail_run(repo, run_id, agent, message)
}

/// Records the outcome of a run as a task note.
///
/// The final verification stays with the user, so this never marks the task
/// done: the turn itself moves it to `InReview`.
pub fn record_result(
    repo: &dyn Repository,
    task_id: i64,
    summary: &str,
) -> Result<TaskNote, AppError> {
    if summary.trim().is_empty() {
        return Err(AppError::Validation(
            "agent run summary cannot be empty".to_string(),
        ));
    }
    notes::add(repo, task_id, summary)
}

#[cfg(test)]
mod tests {
    use crate::db::repository::{
        DependencyRepository, NoteRepository, ProjectRepository, RepositoryPolicy, RunRepository,
        TaskRepository,
    };
    use crate::db::stub::StubRepository;
    use crate::domain::agent_run::AgentRunStatus;
    use crate::domain::error::AppError;
    use crate::domain::task::{Priority, Status};

    use super::{mark_started, prepare, record_result};

    fn project_with_working_dir() -> (StubRepository, tempfile::TempDir, i64, i64) {
        let repo = StubRepository::default();
        let workspace = tempfile::tempdir().unwrap();
        crate::workspace::test_support::repo_with_commit(workspace.path());
        let project = repo
            .create_project("Alpha", "", Some(workspace.path().to_str().unwrap()))
            .unwrap();
        let project_id = project.id.unwrap();
        let version_id = repo.default_version_id(project_id).unwrap();
        (repo, workspace, project_id, version_id)
    }

    fn task(repo: &StubRepository, project_id: i64, version_id: i64) -> i64 {
        repo.create_task(
            project_id,
            version_id,
            "Implement C3",
            "## Context\n\nctx\n\n## Requirements\n\nreq\n\n## Benefits\n\nben",
            Status::Todo,
            Priority::High,
        )
        .unwrap()
        .id
        .unwrap()
    }

    #[test]
    fn begin_and_history_expose_the_runs_of_a_task() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);

        let run = super::begin(&repo, task_id, "claude", "sess-1").unwrap();
        super::attach_transcript(&repo, run.id.unwrap(), "/tmp/1.jsonl").unwrap();
        super::finish(
            &repo,
            run.id.unwrap(),
            AgentRunStatus::Finished,
            Some("end_turn"),
            "summary",
            "closing note",
        )
        .unwrap();

        let history = super::history(&repo, task_id).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].status, AgentRunStatus::Finished);
        assert_eq!(history[0].transcript_path.as_deref(), Some("/tmp/1.jsonl"));
        assert_eq!(repo.list_task_notes(task_id).unwrap().len(), 1);
    }

    #[test]
    fn finishing_twice_does_not_duplicate_the_closing_note() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);
        let run = super::begin(&repo, task_id, "claude", "sess-1").unwrap();
        let run_id = run.id.unwrap();
        let outcome = super::RunOutcome::finished("end_turn");
        let note = super::closing_note("claude", &outcome, "done", false, run_id, None);

        super::finish(
            &repo,
            run_id,
            AgentRunStatus::Finished,
            Some("end_turn"),
            "summary",
            &note,
        )
        .unwrap();
        super::finish(
            &repo,
            run_id,
            AgentRunStatus::Finished,
            Some("end_turn"),
            "summary",
            "a second note must be ignored",
        )
        .unwrap();

        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes[0].content, note);
        assert_eq!(repo.list_agent_runs(task_id).unwrap().len(), 1);
    }

    #[test]
    fn a_failed_launch_is_recorded_without_touching_the_task() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);

        let run =
            super::record_launch_failure(&repo, task_id, "claude", "binary not found").unwrap();

        assert_eq!(run.status, AgentRunStatus::Failed);
        assert_eq!(run.session_id, super::UNSTARTED_SESSION);
        assert!(run.summary.as_deref().unwrap().contains("binary not found"));
        assert_eq!(repo.get_task(task_id).unwrap().status, Status::Todo);
        assert!(
            repo.list_task_notes(task_id)
                .unwrap()
                .iter()
                .any(|note| note.content.contains("binary not found"))
        );
    }

    #[test]
    fn history_refuses_an_unknown_task() {
        let repo = StubRepository::default();
        assert!(matches!(
            super::history(&repo, 999),
            Err(AppError::NotFound)
        ));
    }

    #[test]
    fn prepare_resolves_the_working_dir_and_the_shared_prompt() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);

        let prepared = prepare(&repo, task_id).unwrap();

        assert_eq!(prepared.task_id, task_id);
        assert_eq!(prepared.task_name, "Implement C3");
        assert_eq!(prepared.project_id, project_id);
        assert_eq!(prepared.version_id, version_id);
        assert!(prepared.working_dir.is_dir());
        let detail = super::super::records::task_detail(&repo, task_id).unwrap();
        let dependencies = super::super::dependencies::view(&repo, task_id).unwrap();
        assert_eq!(
            prepared.prompt,
            super::super::prompts::implement_task(&detail, &dependencies)
        );
        assert!(prepared.prompt.contains("Implement C3"));
        assert!(prepared.prompt.contains("## Requirements"));
    }

    #[test]
    fn prepare_refuses_incomplete_dependencies() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let blocker = task(&repo, project_id, version_id);
        let task_id = repo
            .create_task(
                project_id,
                version_id,
                "Blocked",
                "",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap()
            .id
            .unwrap();
        repo.add_dependency(task_id, blocker).unwrap();

        match prepare(&repo, task_id) {
            Err(AppError::DependencyBlocked {
                blockers, message, ..
            }) => {
                assert_eq!(blockers, vec![blocker]);
                assert!(message.contains(&format!("#{blocker}")));
            }
            other => panic!("expected dependency_blocked, got {other:?}"),
        }
    }

    #[test]
    fn prepare_ignores_blockers_that_are_done() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let blocker = task(&repo, project_id, version_id);
        repo.update_task_status(blocker, Status::Done).unwrap();
        let task_id = task(&repo, project_id, version_id);
        repo.add_dependency(task_id, blocker).unwrap();

        assert!(prepare(&repo, task_id).is_ok());
    }

    #[test]
    fn prepare_accepts_an_in_review_task_and_mark_started_reopens_it() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);
        repo.update_task_status(task_id, Status::InReview).unwrap();

        let prepared = prepare(&repo, task_id).expect("in_review can be launched again");
        assert_eq!(prepared.task_id, task_id);
        assert_eq!(
            mark_started(&repo, task_id).unwrap().status,
            Status::InProgress
        );
    }

    #[test]
    fn prepare_refuses_a_done_task() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);
        repo.update_task_status(task_id, Status::Done).unwrap();

        assert!(matches!(
            prepare(&repo, task_id),
            Err(AppError::Validation(message)) if message.contains("already done")
        ));
    }

    #[test]
    fn prepare_requires_an_existing_working_directory() {
        let repo = StubRepository::default();
        let project_id = repo.create_project("Alpha", "", None).unwrap().id.unwrap();
        let version_id = repo.default_version_id(project_id).unwrap();
        let task_id = task(&repo, project_id, version_id);

        assert!(matches!(
            prepare(&repo, task_id),
            Err(AppError::Validation(message)) if message.contains("no working directory")
        ));

        let missing = repo
            .create_project("Beta", "", Some("/definitely/not/a/pmp/workspace"))
            .unwrap()
            .id
            .unwrap();
        let version = repo.default_version_id(missing).unwrap();
        let missing_task = task(&repo, missing, version);
        assert!(matches!(
            prepare(&repo, missing_task),
            Err(AppError::Validation(message)) if message.contains("does not exist")
        ));
    }

    #[test]
    fn mark_started_moves_todo_to_in_progress_and_is_idempotent() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);

        assert_eq!(
            mark_started(&repo, task_id).unwrap().status,
            Status::InProgress
        );
        assert_eq!(
            mark_started(&repo, task_id).unwrap().status,
            Status::InProgress
        );
        assert_eq!(repo.get_task(task_id).unwrap().status, Status::InProgress);
    }

    #[test]
    fn mark_started_reopens_an_in_review_task_and_mark_in_review_moves_it() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);

        assert_eq!(
            mark_started(&repo, task_id).unwrap().status,
            Status::InProgress
        );
        assert_eq!(
            super::mark_in_review(&repo, task_id).unwrap().status,
            Status::InReview
        );
        assert_eq!(
            mark_started(&repo, task_id).unwrap().status,
            Status::InProgress
        );
    }

    #[test]
    fn mark_started_refuses_a_done_task() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);
        repo.update_task_status(task_id, Status::Done).unwrap();
        assert!(matches!(
            mark_started(&repo, task_id),
            Err(AppError::Validation(_))
        ));
    }

    #[test]
    fn finishing_a_successful_run_moves_the_task_to_in_review_once() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);
        mark_started(&repo, task_id).unwrap();
        let run = super::begin(&repo, task_id, "claude", "sess-1").unwrap();
        let run_id = run.id.unwrap();

        super::finish(
            &repo,
            run_id,
            AgentRunStatus::Finished,
            Some("end_turn"),
            "summary",
            "closing note",
        )
        .unwrap();
        assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
        // Retrying finish is harmless and keeps the status.
        super::finish(
            &repo,
            run_id,
            AgentRunStatus::Finished,
            Some("end_turn"),
            "summary",
            "ignored",
        )
        .unwrap();
        assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);

        // A failed or cancelled run never moves an in-progress task to review.
        let other = task(&repo, project_id, version_id);
        mark_started(&repo, other).unwrap();
        let failed = super::begin(&repo, other, "claude", "sess-2").unwrap();
        super::finish(
            &repo,
            failed.id.unwrap(),
            AgentRunStatus::Failed,
            None,
            "failed",
            "failed note",
        )
        .unwrap();
        assert_eq!(repo.get_task(other).unwrap().status, Status::InProgress);
    }

    #[test]
    fn record_result_adds_a_note_without_marking_the_task_done() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);
        mark_started(&repo, task_id).unwrap();

        record_result(&repo, task_id, "Agent run finished (end_turn).\n\nDone.").unwrap();

        assert_eq!(repo.get_task(task_id).unwrap().status, Status::InProgress);
        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].content.contains("Agent run finished"));
    }

    #[test]
    fn blank_results_are_rejected() {
        let (repo, _workspace, project_id, version_id) = project_with_working_dir();
        let task_id = task(&repo, project_id, version_id);

        assert!(matches!(
            record_result(&repo, task_id, "   "),
            Err(AppError::Validation(_))
        ));
        assert!(repo.list_task_notes(task_id).unwrap().is_empty());
    }
}

#[cfg(test)]
mod closing_tests {
    use crate::domain::agent_run::{AgentRunStatus, RunOutcome};

    use super::{MAX_NOTE_BYTES, SUMMARY_FENCE, closing_note, closing_status, closing_summary};

    const RUN_ID: i64 = 7;
    const TRANSCRIPT: &str = "/data/runs/7.jsonl";

    fn note(agent: &str, outcome: &RunOutcome, text: &str, cancel: bool) -> String {
        closing_note(agent, outcome, text, cancel, RUN_ID, Some(TRANSCRIPT))
    }

    fn structured(result: &str, changes: &[&str], verification: &str, next: &str) -> String {
        let mut changes_block = String::new();
        for change in changes {
            changes_block.push_str(&format!("- {change}\n"));
        }
        format!(
            "Working on it.\n\n```{SUMMARY_FENCE}\nresult: {result}\nchanges:\n{changes_block}verification: {verification}\nnext: {next}\n```"
        )
    }

    #[test]
    fn finished_note_names_the_agent_the_stop_reason_and_the_run() {
        let outcome = RunOutcome::finished("end_turn");
        let note = note("claude", &outcome, "Implemented the task.", false);
        assert!(note.contains("Agent run finished with claude (end_turn)"));
        assert!(note.contains("Run #7 · transcript: /data/runs/7.jsonl"));
        assert!(note.contains("Implemented the task."));
        assert_eq!(
            closing_status(&outcome, false),
            (AgentRunStatus::Finished, Some("end_turn".to_string()))
        );
    }

    #[test]
    fn cancelled_note_says_so_and_keeps_the_partial_output() {
        let outcome = RunOutcome::finished("cancelled");
        let note = note("claude", &outcome, "partial", true);
        assert!(note.contains("cancelled"));
        assert!(note.contains("partial"));
        assert_eq!(
            closing_summary("claude", &outcome, true),
            "Agent run cancelled with claude."
        );
        assert_eq!(
            closing_status(&outcome, true),
            (AgentRunStatus::Cancelled, Some("cancelled".to_string()))
        );
    }

    #[test]
    fn a_cancel_requested_turn_is_noted_as_cancelled_even_if_the_agent_ends_it() {
        let note = note("claude", &RunOutcome::finished("end_turn"), "", true);
        assert!(note.contains("cancelled"));
        assert!(!note.contains("finished"));
    }

    #[test]
    fn failed_and_empty_turns_still_produce_a_readable_note() {
        let failed = note("gemini", &RunOutcome::failed("the agent exited"), "", false);
        assert!(failed.contains("Agent run failed with gemini: the agent exited"));
        assert!(failed.contains("no output"));
        assert_eq!(
            closing_status(&RunOutcome::failed("x"), false),
            (AgentRunStatus::Failed, None)
        );
    }

    #[test]
    fn a_structured_summary_is_rendered_under_predictable_headings() {
        let text = format!(
            "some work\n\n```{SUMMARY_FENCE}\nresult: All checks pass.\nchanges:\n- Added the parser\n- Bounded the note\nverification: cargo test\nnext: none\n```"
        );
        let note = note("claude", &RunOutcome::finished("end_turn"), &text, false);
        assert!(note.contains("## Result\n\nAll checks pass."), "{note}");
        assert!(
            note.contains("## Changes\n\n- Added the parser\n- Bounded the note"),
            "{note}"
        );
        assert!(note.contains("## Verification\n\ncargo test"), "{note}");
        assert!(note.contains("## Next\n\nnone"), "{note}");
        assert!(!note.contains(SUMMARY_FENCE), "{note}");
    }

    #[test]
    fn the_last_structured_block_wins_and_changes_are_capped() {
        let first = structured("First", &["old"], "old", "old");
        let last = structured(
            "Second",
            ["a", "b", "c", "d", "e", "f", "g"].as_slice(),
            "cargo test",
            "none",
        );
        let note = note(
            "claude",
            &RunOutcome::finished("end_turn"),
            &format!("{first}\n{last}"),
            false,
        );
        assert!(note.contains("Second"), "{note}");
        assert!(!note.contains("First"), "{note}");
        assert!(note.contains("- e"), "{note}");
        assert!(!note.contains("- f"), "{note}");
        assert!(note.contains("(+2 more)"), "{note}");
    }

    #[test]
    fn spanish_keys_are_accepted_too() {
        let text = format!(
            "```{SUMMARY_FENCE}\nresultado: Listo\ncambios:\n- Uno\nverificación: pnpm test\npendiente: nada\n```"
        );
        let note = note("claude", &RunOutcome::finished("end_turn"), &text, false);
        assert!(note.contains("## Result\n\nListo"), "{note}");
        assert!(note.contains("## Changes\n\n- Uno"), "{note}");
        assert!(note.contains("## Verification\n\npnpm test"), "{note}");
        assert!(note.contains("## Next\n\nnada"), "{note}");
    }

    #[test]
    fn a_missing_block_falls_back_to_the_last_paragraph() {
        let text = "first paragraph\n\nsecond paragraph over\nseveral lines\n";
        let note = note("claude", &RunOutcome::finished("end_turn"), text, false);
        assert!(note.contains("## Last message"), "{note}");
        assert!(
            note.contains("second paragraph over\nseveral lines"),
            "{note}"
        );
        assert!(!note.contains("first paragraph"), "{note}");
    }

    #[test]
    fn an_unterminated_block_still_yields_readable_text() {
        let text = format!("done\n\n```{SUMMARY_FENCE}\nresult: Half written");
        let note = note("claude", &RunOutcome::finished("end_turn"), &text, false);
        assert!(note.contains("Half written"), "{note}");
        assert!(!note.contains(SUMMARY_FENCE), "{note}");
    }

    #[test]
    fn the_note_never_exceeds_the_limit_nor_splits_unicode() {
        let text = "✓ trabajado ".repeat(10_000);
        let note = note("claude", &RunOutcome::finished("end_turn"), &text, false);
        assert!(note.len() <= MAX_NOTE_BYTES, "note is {} bytes", note.len());
        assert!(note.ends_with('…'), "{note}");
        assert!(note.is_char_boundary(note.len()));
    }

    #[test]
    fn a_structured_note_is_brief_for_a_very_long_session() {
        let changes = (0..40).map(|n| format!("change {n}"));
        let mut text = String::new();
        for paragraph in 0..200 {
            text.push_str(&format!("paragraph {paragraph}\n\n"));
        }
        text.push_str(&format!("```{SUMMARY_FENCE}\nresult: ok\nchanges:\n"));
        for change in changes {
            text.push_str(&format!("- {change}\n"));
        }
        text.push_str("verification: cargo test\nnext: none\n```");
        let note = note("claude", &RunOutcome::finished("end_turn"), &text, false);
        assert!(note.len() <= MAX_NOTE_BYTES, "{}", note.len());
        assert!(note.contains("## Verification"), "{note}");
    }

    #[test]
    fn whitespace_only_output_is_reported_as_empty() {
        let note = note("claude", &RunOutcome::finished("end_turn"), " \n\t ", false);
        assert!(note.contains("no output"), "{note}");
        assert!(!note.contains("## Last message"), "{note}");
    }

    #[test]
    fn a_note_without_a_transcript_only_names_the_run() {
        let note = closing_note(
            "claude",
            &RunOutcome::finished("end_turn"),
            "done",
            false,
            RUN_ID,
            None,
        );
        assert!(note.contains("Run #7"), "{note}");
        assert!(!note.contains("transcript"), "{note}");
    }
}

#[cfg(test)]
mod workspace_tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use crate::config::AgentProfile;
    use crate::db::repository::{
        DependencyRepository, ProjectRepository, RepositoryPolicy, RunRepository, TaskRepository,
    };
    use crate::db::stub::StubRepository;
    use crate::domain::agent_run::{AgentRunStatus, CleanupState};
    use crate::domain::error::AppError;
    use crate::domain::task::{Priority, Status};
    use crate::workspace::test_support::{git_in, repo_with_commit};

    use super::{CleanupOptions, cleanup, fail_run, prepare, prepare_resume, provision};

    /// A project bound to a clean repository with one commit, one task, and a
    /// separate directory where worktrees are created.
    struct Fixture {
        repo: StubRepository,
        checkout: tempfile::TempDir,
        worktrees: tempfile::TempDir,
        task_id: i64,
    }

    fn fixture() -> Fixture {
        let repo = StubRepository::default();
        let checkout = tempfile::tempdir().unwrap();
        repo_with_commit(checkout.path());
        let project_id = repo
            .create_project("Alpha", "", Some(checkout.path().to_str().unwrap()))
            .unwrap()
            .id
            .unwrap();
        let version_id = repo.default_version_id(project_id).unwrap();
        let task_id = repo
            .create_task(
                project_id,
                version_id,
                "Implement C22",
                "",
                Status::Todo,
                Priority::High,
            )
            .unwrap()
            .id
            .unwrap();
        Fixture {
            repo,
            checkout,
            worktrees: tempfile::tempdir().unwrap(),
            task_id,
        }
    }

    /// Begins a run and gives it its worktree, as the launch does.
    fn start(fixture: &Fixture) -> (i64, crate::workspace::Workspace) {
        let prepared = prepare(&fixture.repo, fixture.task_id).unwrap();
        let run = super::begin(&fixture.repo, fixture.task_id, "claude", "unstarted").unwrap();
        let run_id = run.id.unwrap();
        let workspace = provision(&fixture.repo, run_id, &prepared, fixture.worktrees.path())
            .expect("the worktree is created");
        (run_id, workspace)
    }

    fn commit_agent_work(workspace: &crate::workspace::Workspace) {
        std::fs::write(workspace.path.join("feature.txt"), "work\n").unwrap();
        git_in(&workspace.path, &["add", "feature.txt"]);
        git_in(&workspace.path, &["commit", "-q", "-m", "agent work"]);
    }

    #[test]
    fn prepare_refuses_a_checkout_with_uncommitted_changes() {
        let fixture = fixture();
        std::fs::write(fixture.checkout.path().join("README.md"), "edited\n").unwrap();
        assert!(matches!(
            prepare(&fixture.repo, fixture.task_id),
            Err(AppError::Validation(message))
                if message.contains("uncommitted change") && message.contains("README.md")
        ));
    }

    #[test]
    fn prepare_refuses_a_directory_that_is_not_a_git_repository() {
        let fixture = fixture();
        let plain = tempfile::tempdir().unwrap();
        let project = fixture.repo.get_task(fixture.task_id).unwrap().project_id;
        fixture
            .repo
            .update_project(project, "Alpha", "", Some(plain.path().to_str().unwrap()))
            .unwrap();
        assert!(matches!(
            prepare(&fixture.repo, fixture.task_id),
            Err(AppError::Validation(message)) if message.contains("not a Git repository")
        ));
    }

    #[test]
    fn prepare_returns_the_checkout_root_for_the_worktree() {
        let fixture = fixture();
        let prepared = prepare(&fixture.repo, fixture.task_id).unwrap();
        assert_eq!(
            prepared.checkout.canonicalize().unwrap(),
            fixture.checkout.path().canonicalize().unwrap()
        );
        assert_eq!(prepared.working_dir, fixture.checkout.path());
    }

    #[test]
    fn provision_creates_the_worktree_and_stores_its_metadata() {
        let fixture = fixture();
        let head = git_in(fixture.checkout.path(), &["rev-parse", "HEAD"]);
        let (run_id, workspace) = start(&fixture);

        let run = fixture.repo.get_agent_run(run_id).unwrap();
        let stored = run.workspace.expect("the run keeps its workspace");
        assert_eq!(stored.state, CleanupState::Active);
        assert_eq!(stored.path, workspace.path.display().to_string());
        assert_eq!(
            stored.branch,
            format!("pmp/task-{}-run-{run_id}", fixture.task_id)
        );
        assert_eq!(stored.base_commit, head);
        assert!(workspace.path.join("README.md").is_file());
    }

    #[test]
    fn a_finished_run_keeps_its_work_for_review() {
        let fixture = fixture();
        let (run_id, workspace) = start(&fixture);
        commit_agent_work(&workspace);

        let run = fail_run(&fixture.repo, run_id, "claude", "agent stopped").unwrap();

        assert_eq!(run.status, AgentRunStatus::Failed);
        assert_eq!(run.workspace.unwrap().state, CleanupState::Retained);
        assert!(workspace.path.exists(), "the worktree is kept");
        assert!(
            !git_in(
                fixture.checkout.path(),
                &["branch", "--list", &workspace.branch]
            )
            .is_empty(),
            "the branch is kept"
        );
    }

    #[test]
    fn a_launch_failure_with_no_work_releases_the_worktree_and_branch() {
        let fixture = fixture();
        let (run_id, workspace) = start(&fixture);

        let run = fail_run(&fixture.repo, run_id, "claude", "binary not found").unwrap();

        assert_eq!(run.workspace.unwrap().state, CleanupState::BranchRemoved);
        assert!(!workspace.path.exists());
        assert!(
            git_in(
                fixture.checkout.path(),
                &["branch", "--list", &workspace.branch]
            )
            .is_empty()
        );
        assert_eq!(
            fixture.repo.get_task(fixture.task_id).unwrap().status,
            Status::Todo
        );
    }

    #[test]
    fn cleanup_refuses_a_run_that_is_still_running() {
        let fixture = fixture();
        let (run_id, _workspace) = start(&fixture);
        assert!(matches!(
            cleanup(&fixture.repo, run_id, CleanupOptions::default()),
            Err(AppError::Validation(message)) if message.contains("still running")
        ));
    }

    #[test]
    fn cleanup_asks_before_discarding_uncommitted_changes() {
        let fixture = fixture();
        let (run_id, workspace) = start(&fixture);
        std::fs::write(workspace.path.join("draft.txt"), "wip\n").unwrap();
        fail_run(&fixture.repo, run_id, "claude", "stopped").unwrap();

        assert!(matches!(
            cleanup(&fixture.repo, run_id, CleanupOptions::default()),
            Err(AppError::ConfirmationRequired { .. })
        ));
        assert!(workspace.path.exists(), "nothing was removed");
        assert_eq!(
            fixture
                .repo
                .get_agent_run(run_id)
                .unwrap()
                .workspace
                .unwrap()
                .state,
            CleanupState::Retained
        );

        let run = cleanup(
            &fixture.repo,
            run_id,
            CleanupOptions {
                discard_changes: true,
                ..CleanupOptions::default()
            },
        )
        .unwrap();
        assert_eq!(run.workspace.unwrap().state, CleanupState::Removed);
        assert!(!workspace.path.exists());
    }

    #[test]
    fn agent_commits_survive_the_worktree_and_need_confirmation_to_delete_the_branch() {
        let fixture = fixture();
        let checkout_head = git_in(fixture.checkout.path(), &["rev-parse", "HEAD"]);
        let (run_id, workspace) = start(&fixture);
        commit_agent_work(&workspace);
        fail_run(&fixture.repo, run_id, "claude", "stopped").unwrap();

        // Removing the worktree keeps the branch and its commit.
        let run = cleanup(&fixture.repo, run_id, CleanupOptions::default()).unwrap();
        assert_eq!(run.workspace.unwrap().state, CleanupState::Removed);
        assert!(!workspace.path.exists());
        assert!(
            !git_in(
                fixture.checkout.path(),
                &["branch", "--list", &workspace.branch]
            )
            .is_empty()
        );
        assert!(!fixture.checkout.path().join("feature.txt").exists());
        assert_eq!(
            git_in(fixture.checkout.path(), &["rev-parse", "HEAD"]),
            checkout_head
        );

        // The branch holds a commit the checkout lacks: deleting it needs more.
        let delete = CleanupOptions {
            delete_branch: true,
            ..CleanupOptions::default()
        };
        assert!(matches!(
            cleanup(&fixture.repo, run_id, delete),
            Err(AppError::ConfirmationRequired { .. })
        ));
        assert_eq!(
            fixture
                .repo
                .get_agent_run(run_id)
                .unwrap()
                .workspace
                .unwrap()
                .state,
            CleanupState::Removed
        );

        let run = cleanup(
            &fixture.repo,
            run_id,
            CleanupOptions {
                delete_branch: true,
                discard_commits: true,
                ..CleanupOptions::default()
            },
        )
        .unwrap();
        assert_eq!(run.workspace.unwrap().state, CleanupState::BranchRemoved);
        assert!(
            git_in(
                fixture.checkout.path(),
                &["branch", "--list", &workspace.branch]
            )
            .is_empty()
        );
    }

    #[test]
    fn a_branch_already_merged_by_the_user_is_deleted_without_confirmation() {
        let fixture = fixture();
        let (run_id, workspace) = start(&fixture);
        commit_agent_work(&workspace);
        fail_run(&fixture.repo, run_id, "claude", "stopped").unwrap();
        // The user merges the work into the checkout themselves.
        git_in(
            fixture.checkout.path(),
            &["merge", "-q", "--ff-only", &workspace.branch],
        );

        let run = cleanup(
            &fixture.repo,
            run_id,
            CleanupOptions {
                delete_branch: true,
                ..CleanupOptions::default()
            },
        )
        .unwrap();
        assert_eq!(run.workspace.unwrap().state, CleanupState::BranchRemoved);
        assert!(
            git_in(
                fixture.checkout.path(),
                &["branch", "--list", &workspace.branch]
            )
            .is_empty()
        );
        assert!(fixture.checkout.path().join("feature.txt").exists());
    }

    #[test]
    fn cleanup_is_idempotent_and_a_run_without_workspace_is_explained() {
        let fixture = fixture();
        let (run_id, workspace) = start(&fixture);
        // Unsaved work keeps the worktree, so the cleanup has something to do.
        std::fs::write(workspace.path.join("draft.txt"), "wip\n").unwrap();
        fail_run(&fixture.repo, run_id, "claude", "stopped").unwrap();
        cleanup(
            &fixture.repo,
            run_id,
            CleanupOptions {
                discard_changes: true,
                ..CleanupOptions::default()
            },
        )
        .unwrap();
        // Cleaning up again changes nothing and does not fail.
        let again = cleanup(&fixture.repo, run_id, CleanupOptions::default()).unwrap();
        assert_eq!(again.workspace.unwrap().state, CleanupState::Removed);

        let bare = super::begin(&fixture.repo, fixture.task_id, "claude", "unstarted").unwrap();
        assert!(matches!(
            cleanup(&fixture.repo, bare.id.unwrap(), CleanupOptions::default()),
            Err(AppError::Validation(message)) if message.contains("no isolated worktree")
        ));
    }

    #[test]
    fn a_worktree_directory_inside_the_checkout_is_refused_before_provisioning() {
        let fixture = fixture();
        let prepared = prepare(&fixture.repo, fixture.task_id).unwrap();
        let run = super::begin(&fixture.repo, fixture.task_id, "claude", "unstarted").unwrap();
        let inside: PathBuf = fixture.checkout.path().join("worktrees");
        assert!(provision(&fixture.repo, run.id.unwrap(), &prepared, &inside).is_err());
        assert!(
            fixture
                .repo
                .get_agent_run(run.id.unwrap())
                .unwrap()
                .workspace
                .is_none()
        );
    }

    fn profiles() -> BTreeMap<String, AgentProfile> {
        BTreeMap::from([(
            "claude".to_string(),
            AgentProfile {
                command: "claude-agent-acp".to_string(),
                args: Vec::new(),
                env: BTreeMap::new(),
                model: None,
            },
        )])
    }

    /// A failed run whose worktree is retained and whose directory exists.
    fn retained_run() -> (Fixture, i64, crate::workspace::Workspace) {
        let fixture = fixture();
        let (run_id, workspace) = start(&fixture);
        fixture
            .repo
            .set_agent_run_session(run_id, "sess-old")
            .unwrap();
        fixture
            .repo
            .finish_agent_run(
                run_id,
                AgentRunStatus::Failed,
                None,
                "Agent run failed.",
                "Agent run failed.\n\nStopped.",
            )
            .unwrap();
        (fixture, run_id, workspace)
    }

    #[test]
    fn prepare_resume_accepts_a_terminal_retained_run_without_checking_dependencies() {
        let (fixture, run_id, workspace) = retained_run();
        fixture
            .repo
            .set_agent_run_transcript(run_id, "/tmp/runs/1.jsonl")
            .unwrap();
        fixture
            .repo
            .set_agent_run_model(run_id, Some("sonnet"))
            .unwrap();
        let blocker = fixture
            .repo
            .create_task(
                fixture.repo.get_task(fixture.task_id).unwrap().project_id,
                fixture.repo.get_task(fixture.task_id).unwrap().version_id,
                "Still todo blocker",
                "",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap()
            .id
            .unwrap();
        fixture
            .repo
            .add_dependency(fixture.task_id, blocker)
            .unwrap();

        let prepared = prepare_resume(&fixture.repo, run_id, &profiles()).unwrap();

        assert_eq!(prepared.run_id, run_id);
        assert_eq!(prepared.task_id, fixture.task_id);
        assert_eq!(prepared.task_name, "Implement C22");
        assert_eq!(prepared.agent, "claude");
        assert_eq!(prepared.profile.command, "claude-agent-acp");
        assert_eq!(prepared.session_id, "sess-old");
        assert_eq!(prepared.workspace, workspace.path);
        assert_eq!(prepared.model.as_deref(), Some("sonnet"));
        assert_eq!(
            prepared.transcript_path.as_deref(),
            Some(std::path::Path::new("/tmp/runs/1.jsonl"))
        );
    }

    #[test]
    fn prepare_resume_rejects_unknown_running_and_unstarted_runs() {
        let fixture = fixture();
        assert!(matches!(
            prepare_resume(&fixture.repo, 999, &profiles()),
            Err(AppError::NotFound)
        ));

        let (running_id, _workspace) = start(&fixture);
        assert!(matches!(
            prepare_resume(&fixture.repo, running_id, &profiles()),
            Err(AppError::Validation(message)) if message.contains("still running")
        ));

        // The retained row records the real ACP session id once one exists.
        fixture
            .repo
            .set_agent_run_session(running_id, "sess-real")
            .unwrap();
        fixture
            .repo
            .finish_agent_run(
                running_id,
                AgentRunStatus::Cancelled,
                Some("cancelled"),
                "cancelled",
                "cancelled note",
            )
            .unwrap();
        fixture
            .repo
            .set_agent_run_session(running_id, "unstarted")
            .unwrap();
        assert!(matches!(
            prepare_resume(&fixture.repo, running_id, &profiles()),
            Err(AppError::Validation(message)) if message.contains("unstarted")
        ));
    }

    #[test]
    fn prepare_resume_rejects_missing_or_removed_worktrees() {
        let (fixture, run_id, workspace) = retained_run();
        fixture
            .repo
            .set_agent_run_cleanup_state(run_id, CleanupState::Removed)
            .unwrap();
        assert!(matches!(
            prepare_resume(&fixture.repo, run_id, &profiles()),
            Err(AppError::Validation(message)) if message.contains("retained")
        ));
        fixture
            .repo
            .set_agent_run_cleanup_state(run_id, CleanupState::BranchRemoved)
            .unwrap();
        assert!(matches!(
            prepare_resume(&fixture.repo, run_id, &profiles()),
            Err(AppError::Validation(message)) if message.contains("retained")
        ));
        drop(workspace);

        let (fixture, run_id, workspace) = retained_run();
        std::fs::remove_dir_all(&workspace.path).unwrap();
        assert!(matches!(
            prepare_resume(&fixture.repo, run_id, &profiles()),
            Err(AppError::Validation(message))
                if message.contains("no longer exists")
        ));

        let bare = fixture
            .repo
            .begin_agent_run(fixture.task_id, "claude", "sess-1")
            .unwrap();
        fixture
            .repo
            .finish_agent_run(
                bare.id.unwrap(),
                AgentRunStatus::Failed,
                None,
                "failed",
                "failed note",
            )
            .unwrap();
        assert!(matches!(
            prepare_resume(&fixture.repo, bare.id.unwrap(), &profiles()),
            Err(AppError::Validation(message)) if message.contains("no retained worktree")
        ));
    }

    #[test]
    fn prepare_resume_rejects_done_tasks_and_missing_profiles() {
        let (fixture, run_id, _workspace) = retained_run();
        fixture
            .repo
            .update_task_status(fixture.task_id, Status::Done)
            .unwrap();
        assert!(matches!(
            prepare_resume(&fixture.repo, run_id, &profiles()),
            Err(AppError::Validation(message))
                if message.contains("already done") && message.contains("reopen it")
        ));

        let (fixture, run_id, _workspace) = retained_run();
        assert!(matches!(
            prepare_resume(&fixture.repo, run_id, &BTreeMap::new()),
            Err(AppError::Validation(message))
                if message.contains("claude") && message.contains("not configured")
        ));
    }
}
