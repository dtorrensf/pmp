// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the task list knows about the agent run in flight.

/// How the active agent indicator should look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveAgentState {
    /// The agent is starting, working, choosing a model or waiting for a
    /// permission.
    Working,
    /// The user asked to stop; the turn is still winding down.
    Stopping,
}

/// The task currently being implemented by an ACP agent in this TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveAgentTask {
    pub task_id: i64,
    pub state: ActiveAgentState,
}
