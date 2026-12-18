// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! One attempt to implement a task with an ACP agent.
//!
//! The row keeps the metadata a later query needs (which profile ran, when it
//! started and ended, how it ended and a short summary). The detailed stream of
//! protocol updates lives outside SQLite, in the file pointed to by
//! [`AgentRun::transcript_path`], so a long turn never inflates the shared
//! database.

use serde::{Deserialize, Serialize};

/// Lifecycle of one agent run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunStatus {
    /// The prompt was sent and the turn has not ended yet.
    Running,
    /// The agent ended its turn on its own.
    Finished,
    /// The agent or the transport failed.
    Failed,
    /// The user asked to stop the turn.
    Cancelled,
}

impl AgentRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parses the value stored in SQLite. Returns `None` for an unknown status,
    /// so a corrupted row is reported instead of silently misclassified.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "running" => Some(Self::Running),
            "finished" => Some(Self::Finished),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// Whether the run already reached one of its end states.
    pub fn is_terminal(self) -> bool {
        self != Self::Running
    }

    /// Short label for the TUI and diagnostics.
    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// How one prompt turn ended, as the shared use case sees it.
///
/// The stop reason is kept as text so the application layer does not depend on
/// the ACP transport types. The TUI and the headless CLI both map it to the
/// same status, summary and closing note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// The agent answered with a stop reason (`end_turn`, `cancelled`, ...).
    Finished(String),
    /// The request failed: the connection broke, timed out or the agent
    /// rejected it. The message is already the user-facing one.
    Failed(String),
}

impl RunOutcome {
    /// A turn that ended with `stop_reason`.
    pub fn finished(stop_reason: impl Into<String>) -> Self {
        Self::Finished(stop_reason.into())
    }

    /// A turn that failed with a user-facing message.
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }

    /// The agent's stop reason, when it ended the turn itself.
    pub fn stop_reason(&self) -> Option<&str> {
        match self {
            Self::Finished(reason) => Some(reason),
            Self::Failed(_) => None,
        }
    }

    /// Whether the turn ended because it was cancelled, by us or by the agent.
    pub fn is_cancelled(&self) -> bool {
        self.stop_reason() == Some(AgentRunStatus::Cancelled.as_str())
    }
}

/// Where the work of a run is kept after the agent stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CleanupState {
    /// The run is still going and its worktree is in use.
    Active,
    /// The run ended; its worktree and branch are kept for review.
    Retained,
    /// The worktree was removed explicitly; the branch keeps the commits.
    Removed,
    /// The worktree and the branch were removed explicitly.
    BranchRemoved,
}

impl CleanupState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Retained => "retained",
            Self::Removed => "removed",
            Self::BranchRemoved => "branch_removed",
        }
    }

    /// Parses the value stored in SQLite; `None` for an unknown value.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "retained" => Some(Self::Retained),
            "removed" => Some(Self::Removed),
            "branch_removed" => Some(Self::BranchRemoved),
            _ => None,
        }
    }

    /// Whether the worktree directory is expected to exist on disk.
    pub fn has_worktree(self) -> bool {
        matches!(self, Self::Active | Self::Retained)
    }
}

/// The isolated Git workspace a run works in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RunWorkspace {
    /// Checkout the worktree was created from (the repository top level).
    pub repository_path: String,
    /// Worktree directory the agent runs in, under `<data dir>/worktrees/`.
    pub path: String,
    /// Branch checked out in the worktree, unique per run.
    pub branch: String,
    /// Commit the branch started from: the checkout's HEAD at launch.
    pub base_commit: String,
    pub state: CleanupState,
}

/// Persisted metadata of one run of an agent over a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentRun {
    pub id: Option<i64>,
    pub task_id: i64,
    /// Name of the `[agents.<name>]` profile that was launched.
    pub agent_profile: String,
    /// ACP session id reported by the agent.
    pub session_id: String,
    pub status: AgentRunStatus,
    pub started_at: String,
    pub finished_at: Option<String>,
    /// ACP stop reason (`end_turn`, `cancelled`, ...), when the agent sent one.
    pub stop_reason: Option<String>,
    /// One-line outcome, safe to show in a list.
    pub summary: Option<String>,
    /// JSONL file with the streamed `session/update` notifications, under
    /// `<data dir>/runs/`. `None` when the transcript could not be written.
    pub transcript_path: Option<String>,
    /// Effective model selected for the session, when the agent announced a
    /// model selector. `None` keeps the agent's own default.
    pub model: Option<String>,
    /// The worktree, branch and base commit the run worked on. `None` for
    /// runs that never got a workspace.
    pub workspace: Option<RunWorkspace>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> AgentRun {
        AgentRun {
            id: Some(1),
            task_id: 7,
            agent_profile: "claude".to_string(),
            session_id: "sess-1".to_string(),
            status: AgentRunStatus::Finished,
            started_at: "2026-11-29 10:00:00".to_string(),
            finished_at: Some("2026-11-29 10:01:00".to_string()),
            stop_reason: Some("end_turn".to_string()),
            summary: Some("Agent run finished with claude (end_turn)".to_string()),
            transcript_path: Some("/data/pmp/runs/1.jsonl".to_string()),
            model: Some("sonnet".to_string()),
            workspace: None,
        }
    }

    #[test]
    fn status_round_trips_through_its_stored_form() {
        for status in [
            AgentRunStatus::Running,
            AgentRunStatus::Finished,
            AgentRunStatus::Failed,
            AgentRunStatus::Cancelled,
        ] {
            assert_eq!(AgentRunStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(AgentRunStatus::parse("unknown"), None);
        assert!(!AgentRunStatus::Running.is_terminal());
        assert!(AgentRunStatus::Finished.is_terminal());
        assert!(AgentRunStatus::Failed.is_terminal());
        assert!(AgentRunStatus::Cancelled.is_terminal());
    }

    #[test]
    fn cleanup_state_round_trips_and_marks_the_worktree_presence() {
        for state in [
            CleanupState::Active,
            CleanupState::Retained,
            CleanupState::Removed,
            CleanupState::BranchRemoved,
        ] {
            assert_eq!(CleanupState::parse(state.as_str()), Some(state));
        }
        assert_eq!(CleanupState::parse("merged"), None);
        assert!(CleanupState::Retained.has_worktree());
        assert!(!CleanupState::Removed.has_worktree());
    }

    #[test]
    fn an_agent_run_serializes_with_snake_case_status() {
        let json = serde_json::to_value(sample()).unwrap();
        assert_eq!(json["status"], "finished");
        assert_eq!(json["task_id"], 7);
        assert_eq!(json["agent_profile"], "claude");
        assert_eq!(json["transcript_path"], "/data/pmp/runs/1.jsonl");
        assert_eq!(json["model"], "sonnet");
    }
}
