// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Live agent activity and the TUI state of one implementation run.
//!
//! The loop is the only place that sees agent events, so it records them here:
//! the status strip shows a compact summary and the agent panel shows the live
//! chat conversation or a saved transcript, with an overlay for run history.
//!
//! Recording an update never touches the repository: an agent writes to PMP
//! through the MCP tools, not through the TUI. Only the end of a turn writes
//! one closing note, so the user keeps the final verification. Permission
//! decisions are operational detail: the session transcript records them and
//! the task history stays clean.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyModifiers};

use crate::acp::{
    AcpEvent, Decision, ModelChoice, ModelPicker, Rule, SessionId, SessionUpdate, Usage,
};
use crate::app::App;
use crate::application::assistant::{FormDraft, PreparedAssistant};
use crate::application::runs::{self, CleanupOptions, PreparedResume, PreparedRun};
use crate::config::AgentProfile;
use crate::domain::agent_run::{AgentRun as RunRecord, AgentRunStatus, CleanupState};
use crate::domain::error::AppError;
use crate::screens::components::agent::{
    ActiveSession, AgentPanelView, AgentRunState, AgentStatus, FollowUpView, IdleCountdown,
    PERMISSION_CHOICES, PermissionDialog, PlanStep, ToolCallView,
};
use crate::tui::events::{
    AgentEvent, AgentSessionClosed, AgentTurnFinished, AgentTurnStarted, PermissionAsk,
};
use crate::tui::sessions::ResumedRun;
use crate::tui::transcript::{self, Actor, Message, MessageKind};

/// The decision behind each choice of the permission dialog, in the order of
/// [`PERMISSION_CHOICES`].
const PERMISSION_DECISIONS: [Decision; 3] =
    [Decision::AllowOnce, Decision::AllowAlways, Decision::Deny];

/// What the TUI knows about one agent session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentActivity {
    /// Profile the session was launched with.
    pub agent: String,
    /// Latest meaningful context-window usage reported by the agent.
    ///
    /// Initial `used = 0` reports only announce the window size, so they are
    /// never stored here; the last positive report of the session is kept
    /// across turns and follow-ups.
    pub usage: Option<Usage>,
    /// Every streamed text chunk, capped so a long turn stays bounded.
    pub output: String,
    /// The conversation so far, attributed per participant.
    pub messages: Vec<Message>,
    /// Last plan reported by the agent.
    pub plan: Vec<PlanStep>,
    /// Recent tool calls, oldest first.
    pub tools: Vec<ToolCallView>,
    /// Whether the connection to the agent ended.
    pub closed: bool,
}

/// The modal session panel: which task it shows, the selected run, how far the
/// chat is scrolled up and the persisted runs loaded when it opened.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentPanel {
    pub task_id: i64,
    pub task_name: String,
    /// Lines scrolled up from the newest output; `0` follows the tail.
    pub scroll: usize,
    /// Whether the history overlay is open.
    pub history_open: bool,
    /// Whether the Output tab shows the agent's thinking; `t` toggles it and
    /// it starts hidden. View-only: the transcript keeps every block.
    pub show_thinking: bool,
    pub history: Vec<RunRecord>,
    /// Index in `history` of the run whose transcript is loaded.
    pub selected_run: usize,
    /// Transcript text of the selected finished run, when available.
    pub transcript: Option<String>,
    /// Whether the output tab follows the live session.
    pub show_live: bool,
    /// Draft of the follow-up box.
    pub input: String,
    /// Cursor of the draft, counted in characters.
    pub input_cursor: usize,
    /// Whether the follow-up box takes the keys.
    pub input_focused: bool,
    /// The cleanup of the selected run, while it awaits the user's answer.
    pub cleanup: Option<CleanupPrompt>,
}

/// A follow-up the user typed but did not send when leaving the panel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentDraft {
    pub text: String,
    pub cursor: usize,
}

/// A cleanup of a finished run the user is asked to confirm. Nothing is
/// removed until `y`, and uncommitted work or unmerged commits need a second
/// `y` that explicitly discards them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupPrompt {
    pub run_id: i64,
    /// Also delete the branch, toggled with `b`.
    pub delete_branch: bool,
    /// The last attempt was refused for uncommitted changes or commits; the
    /// next `y` discards them.
    pub discard: bool,
    /// The question, or the refusal, shown in the panel.
    pub text: String,
}

/// One task sent to an agent, from validation to the closing note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRun {
    pub task_id: i64,
    pub task_name: String,
    pub version_id: i64,
    pub agent: String,
    /// The implementation brief sent before the first turn.
    pub prompt: String,
    /// `None` while the process and the session are being created.
    pub session: Option<SessionId>,
    /// The persisted run, known once the session sent its first prompt.
    pub run_id: Option<i64>,
    /// 1-based turn the session is in.
    pub turn: u32,
    /// Follow-ups waiting for the current turn to end.
    pub queued: usize,
    pub state: AgentRunState,
    /// Effective model of the session, once the agent reported one.
    pub model: Option<String>,
    /// The user asked to cancel before the session existed.
    pub cancel_requested: bool,
    /// Whether the last finished turn was cancelled. The task is not awaiting
    /// acceptance even if its stored status is already `in_review`.
    pub last_turn_cancelled: bool,
    /// When the idle session closes itself; `None` while busy or disabled.
    pub idle_deadline: Option<Instant>,
    /// The user chose to keep this wait open; cleared by the next turn.
    pub idle_keep_open: bool,
    /// When the countdown was paused by a focused composer or a draft.
    pub idle_paused_since: Option<Instant>,
    /// A close was requested and the loop has not processed it yet.
    pub closing: bool,
}

/// What the user is confirming when a running session blocks an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmationAction {
    /// Close the waiting session and launch the prepared run.
    StartTask(PreparedRun),
    /// Cancel the running turn, close its session and then mark the task done.
    CompleteTask { task_id: i64 },
}

/// Question shown when a session must be closed before an explicit user
/// action. Nothing changes until the user answers `y`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfirmation {
    pub action: ConfirmationAction,
    pub text: String,
}

/// Largest streamed output kept for the panel, in bytes. Older text is
/// dropped from the front, so the newest output is always available.
const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Upper bound of tool calls kept per session.
const MAX_TOOLS: usize = 50;

/// A validated run waiting for the loop to launch it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRequest {
    pub agent: String,
    pub prepared: PreparedRun,
}

/// What the agent picker will launch once the user chooses a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerTarget {
    Run(Box<PreparedRun>),
    Assistant {
        draft: Box<FormDraft>,
        prepared: Box<PreparedAssistant>,
    },
}

/// Profile selection when `config.toml` defines more than one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPicker {
    pub target: PickerTarget,
    pub agents: Vec<String>,
    pub selected: usize,
}

/// Model selection shown after the session exists and before the first prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPickerState {
    pub session: SessionId,
    pub agent: String,
    /// Task of the run, or `None` for a form assistant.
    pub task_id: Option<i64>,
    pub choices: Vec<ModelChoice>,
    pub selected: usize,
}

impl App {
    /// Installs the resolved `[agents.*]` profiles once, at startup.
    pub fn set_agent_profiles(&mut self, profiles: BTreeMap<String, AgentProfile>) {
        self.agent_profiles = profiles;
    }

    /// The profile with this name, for the loop that launches it.
    pub fn agent_profile(&self, name: &str) -> Option<&AgentProfile> {
        self.agent_profiles.get(name)
    }

    /// The run currently in flight, if any.
    pub fn agent_run(&self) -> Option<&AgentRun> {
        self.active_run.as_ref()
    }

    /// Data for the status strip, borrowing the live activity of the session.
    pub fn agent_status(&self) -> Option<AgentStatus<'_>> {
        let run = self.active_run.as_ref()?;
        let activity = run
            .session
            .as_ref()
            .and_then(|session| self.agents.get(session));
        Some(AgentStatus {
            agent: &run.agent,
            task_id: run.task_id,
            task_name: &run.task_name,
            state: run.state,
            model: run.model.as_deref(),
            usage: activity.and_then(|activity| activity.usage.as_ref()),
            idle: self.idle_countdown(run),
        })
    }

    /// Opens the session panel for `task_id`, loading its persisted history.
    /// When the task has a live run, the output starts on that session;
    /// otherwise it loads the newest saved transcript.
    pub(crate) fn open_agent_panel(&mut self, task_id: i64) {
        let task = match self.repo.get_task(task_id) {
            Ok(task) => task,
            Err(error) => {
                self.push_error(error.user_message());
                return;
            }
        };
        let history = match runs::history(self.repo.as_ref(), task_id) {
            Ok(history) => history,
            Err(error) => {
                self.push_error(error.user_message());
                return;
            }
        };
        let show_live = self
            .active_run
            .as_ref()
            .is_some_and(|run| run.task_id == task_id);
        let draft = self.agent_drafts.remove(&task_id).unwrap_or_default();
        self.agent_panel = Some(AgentPanel {
            task_id,
            task_name: task.name,
            scroll: 0,
            history_open: false,
            show_thinking: false,
            history,
            selected_run: 0,
            transcript: None,
            show_live,
            input: draft.text,
            input_cursor: draft.cursor,
            input_focused: false,
            cleanup: None,
        });
        if !show_live {
            self.load_selected_transcript();
        }
    }

    /// Loads the transcript of the run selected in the panel. A missing file
    /// becomes an error toast; the panel stays open with its placeholder.
    fn load_selected_transcript(&mut self) {
        let Some(run) = self
            .agent_panel
            .as_ref()
            .and_then(|panel| panel.history.get(panel.selected_run).cloned())
        else {
            return;
        };
        let Some(path) = run.transcript_path.as_deref() else {
            if let Some(panel) = self.agent_panel.as_mut() {
                panel.transcript = None;
            }
            return;
        };
        match transcript::read(Path::new(path)) {
            Ok(text) => {
                if let Some(panel) = self.agent_panel.as_mut() {
                    panel.transcript = Some(text);
                }
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    path,
                    run = run.id.unwrap_or_default(),
                    "cannot read the agent run transcript"
                );
                self.push_error(format!(
                    "The transcript of run #{} is no longer available",
                    run.id.unwrap_or_default()
                ));
            }
        }
    }

    /// Whether the live session of `task_id` finished a successful turn and
    /// its task waits in `in_review` for the user's explicit acceptance. The
    /// task status is read from the repository so external writes are
    /// reflected on the next frame.
    fn is_awaiting_review(&self, task_id: i64) -> bool {
        let Some(run) = self
            .active_run
            .as_ref()
            .filter(|run| run.task_id == task_id)
        else {
            return false;
        };
        if run.state != AgentRunState::WaitingReply
            || run.closing
            || run.cancel_requested
            || run.last_turn_cancelled
            || run.queued > 0
        {
            return false;
        }
        self.repo
            .get_task(task_id)
            .is_ok_and(|task| task.status == crate::domain::task::Status::InReview)
    }

    /// The panel data for the render pass, including the live session when it
    /// belongs to the panel's task.
    pub fn agent_panel_view(&self) -> Option<AgentPanelView<'_>> {
        let panel = self.agent_panel.as_ref()?;
        let awaiting_review = self.is_awaiting_review(panel.task_id);
        let active = self
            .active_run
            .as_ref()
            .filter(|run| run.task_id == panel.task_id)
            .map(|run| {
                let activity = run
                    .session
                    .as_ref()
                    .and_then(|session| self.agents.get(session));
                let record = run.session.as_ref().and_then(|session| {
                    panel
                        .history
                        .iter()
                        .find(|record| record.session_id == session.as_str())
                });
                ActiveSession {
                    agent: &run.agent,
                    state: run.state,
                    run_id: run.run_id.or_else(|| record.and_then(|record| record.id)),
                    workspace: record.and_then(|record| record.workspace.as_ref()),
                    model: run.model.as_deref(),
                    usage: activity.and_then(|activity| activity.usage.as_ref()),
                    closed: activity.is_some_and(|activity| activity.closed),
                    turn: run.turn,
                    queued: run.queued,
                    output: activity.map_or("", |activity| activity.output.as_str()),
                    messages: activity.map_or(&[], |activity| activity.messages.as_slice()),
                    idle: self.idle_countdown(run),
                }
            });
        let follow_up = active.as_ref().map(|active| FollowUpView {
            text: &panel.input,
            cursor: panel.input_cursor,
            focused: panel.input_focused,
            queued: active.queued,
            turn: active.turn,
            idle: active.state == AgentRunState::WaitingReply,
        });
        Some(AgentPanelView {
            task_id: panel.task_id,
            task_name: &panel.task_name,
            active,
            history: &panel.history,
            selected_run: panel.selected_run,
            transcript: panel.transcript.as_deref(),
            show_live: panel.show_live,
            history_open: panel.history_open,
            scroll: panel.scroll,
            show_thinking: panel.show_thinking,
            follow_up,
            cleanup: panel.cleanup.as_ref().map(|prompt| prompt.text.as_str()),
            awaiting_review,
        })
    }

    pub fn is_agent_panel_open(&self) -> bool {
        self.agent_panel.is_some()
    }

    /// Sets how long a finished turn waits for a reply. Zero disables the
    /// automatic close. The composition root injects the configured value.
    pub fn set_agent_idle_timeout(&mut self, timeout: Duration) {
        self.agent_idle_timeout = timeout;
    }

    /// The configured idle timeout.
    pub fn agent_idle_timeout(&self) -> Duration {
        self.agent_idle_timeout
    }

    /// The question shown before closing a waiting session to start another
    /// task, when there is one.
    pub fn agent_confirmation(&self) -> Option<&str> {
        self.agent_confirmation
            .as_ref()
            .map(|confirmation| confirmation.text.as_str())
    }

    /// Whether the countdown is paused because the user is composing a reply.
    pub(crate) fn idle_paused(&self, task_id: i64) -> bool {
        let panel_draft = self.agent_panel.as_ref().is_some_and(|panel| {
            panel.task_id == task_id && (panel.input_focused || !panel.input.is_empty())
        });
        let saved_draft = self
            .agent_drafts
            .get(&task_id)
            .is_some_and(|draft| !draft.text.is_empty());
        panel_draft || saved_draft
    }

    /// The countdown data for the header, the strip and the panel.
    fn idle_countdown(&self, run: &AgentRun) -> Option<IdleCountdown> {
        if run.state != AgentRunState::WaitingReply || run.closing {
            return None;
        }
        let paused = self.idle_paused(run.task_id);
        let remaining = run
            .idle_deadline
            .map(|deadline| deadline.saturating_duration_since((self.clock)()));
        Some(IdleCountdown {
            enabled: !self.agent_idle_timeout.is_zero(),
            keep_open: run.idle_keep_open,
            paused,
            remaining,
        })
    }

    /// Reloads the panel history after a run of the same task finishes.
    fn refresh_agent_panel(&mut self, task_id: i64) {
        if !self
            .agent_panel
            .as_ref()
            .is_some_and(|panel| panel.task_id == task_id)
        {
            return;
        }
        match runs::history(self.repo.as_ref(), task_id) {
            Ok(history) => {
                let show_live = self
                    .active_run
                    .as_ref()
                    .is_some_and(|run| run.task_id == task_id);
                if let Some(panel) = self.agent_panel.as_mut() {
                    panel.history = history;
                    panel.selected_run = 0;
                    panel.transcript = None;
                    panel.show_live = show_live;
                }
                if !show_live {
                    self.load_selected_transcript();
                }
            }
            Err(error) => self.push_error(error.user_message()),
        }
    }

    /// The profile picker data, when it is open.
    pub fn agent_picker(&self) -> Option<(&[String], usize)> {
        self.agent_picker
            .as_ref()
            .map(|picker| (picker.agents.as_slice(), picker.selected))
    }

    /// Validates `task_id` and either queues the run or opens the profile
    /// picker. Every refusal becomes an error toast; nothing is launched.
    pub(crate) fn request_task_run(&mut self, task_id: i64) {
        if self.agent_picker.is_some() {
            return;
        }
        if let Some(run) = self.active_run.as_ref() {
            if run.state != AgentRunState::WaitingReply {
                self.push_error(
                    "an agent run is already in progress; wait for its turn or press \
                     Ctrl+x to cancel it before starting another task",
                );
                return;
            }
            // The previous turn is idle: validate the new task now and ask
            // before closing a session the user may still want to reply to.
            let prepared = match runs::prepare(self.repo.as_ref(), task_id) {
                Ok(prepared) => prepared,
                Err(error) => {
                    self.push_error(error.user_message());
                    return;
                }
            };
            let text = format!(
                "Agent {} is waiting for a reply on #{} {}. Close its session and start #{} {}? y continue · n cancel",
                run.agent, run.task_id, run.task_name, prepared.task_id, prepared.task_name
            );
            self.agent_confirmation = Some(AgentConfirmation {
                action: ConfirmationAction::StartTask(prepared),
                text,
            });
            return;
        }
        let prepared = match runs::prepare(self.repo.as_ref(), task_id) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.push_error(error.user_message());
                return;
            }
        };
        self.launch_prepared(prepared);
    }

    /// Picks the profile for a validated run and queues it.
    fn launch_prepared(&mut self, prepared: PreparedRun) {
        let agents: Vec<String> = self.agent_profiles.keys().cloned().collect();
        match agents.len() {
            0 => self.push_error(
                "no agent profiles are configured; run 'pmp agents setup' or add an \
                 [agents.<name>] entry to config.toml",
            ),
            1 => self.queue_run(agents[0].clone(), prepared),
            _ => {
                self.agent_picker = Some(AgentPicker {
                    target: PickerTarget::Run(Box::new(prepared)),
                    agents,
                    selected: 0,
                });
            }
        }
    }

    /// Hands the pending run to the picker once the previous session is gone.
    fn launch_pending_after_close(&mut self) {
        if let Some(prepared) = self.pending_run_after_close.take() {
            self.launch_prepared(prepared);
        }
    }

    fn handle_agent_confirmation_key(&mut self, code: KeyCode) {
        let Some(confirmation) = self.agent_confirmation.take() else {
            return;
        };
        if !matches!(code, KeyCode::Char('y' | 'Y')) {
            return;
        }
        match confirmation.action {
            ConfirmationAction::StartTask(prepared) => {
                self.pending_run_after_close = Some(prepared);
                self.request_session_close();
            }
            ConfirmationAction::CompleteTask { task_id } => {
                self.pending_done_after_close = Some(task_id);
                if self
                    .active_run
                    .as_ref()
                    .is_some_and(|run| run.session.is_none())
                {
                    // The launch has not produced a session yet: there is
                    // nothing to cancel, so settle the user's action now.
                    self.active_run = None;
                    self.pending_agent_request = None;
                    self.apply_pending_done();
                } else {
                    self.request_session_close();
                }
            }
        }
    }

    /// Marks the task done only after its ACP session is gone. Called by the
    /// explicit TUI action; MCP writes never take this path.
    fn apply_pending_done(&mut self) {
        let Some(task_id) = self.pending_done_after_close.take() else {
            return;
        };
        let screen = self.screen.clone();
        let result = super::task_actions::update_status(
            self.repo.as_ref(),
            task_id,
            crate::domain::task::Status::Done,
            screen,
        );
        if let Some(action) = self.settle(result) {
            self.dispatch(action);
        }
    }

    /// Explicit TUI acceptance from the agent panel: only an idle live
    /// session on an `in_review` task qualifies. It reuses the deferred-done
    /// path so the session closes before `update_status` runs and dependency
    /// validation still applies.
    fn accept_awaiting_task(&mut self, task_id: i64) {
        if !self.is_awaiting_review(task_id) {
            return;
        }
        self.defer_done_for_agent(task_id);
    }

    /// Explicit TUI action: mark `task_id` done. A live session must be
    /// resolved first: idle sessions close silently, a working turn asks for
    /// confirmation. Returns `true` when the status update was deferred, so
    /// the caller must not write it now.
    pub(crate) fn defer_done_for_agent(&mut self, task_id: i64) -> bool {
        let Some(run) = self
            .active_run
            .as_ref()
            .filter(|run| run.task_id == task_id)
        else {
            return false;
        };
        match run.state {
            AgentRunState::WaitingReply => {
                self.pending_done_after_close = Some(task_id);
                self.request_session_close();
                true
            }
            state if state.is_busy() => {
                self.agent_confirmation = Some(AgentConfirmation {
                    action: ConfirmationAction::CompleteTask { task_id },
                    text: format!(
                        "Agent {} is still working on #{} {}. Marking it done cancels the turn, \
                         closes the session and discards queued follow-ups. Continue? y mark done · n cancel",
                        run.agent, run.task_id, run.task_name
                    ),
                });
                true
            }
            _ => false,
        }
    }

    fn queue_run(&mut self, agent: String, prepared: PreparedRun) {
        self.agent_picker = None;
        let task_id = prepared.task_id;
        self.active_run = Some(AgentRun {
            task_id,
            task_name: prepared.task_name.clone(),
            version_id: prepared.version_id,
            agent: agent.clone(),
            prompt: prepared.prompt.clone(),
            session: None,
            run_id: None,
            turn: 0,
            queued: 0,
            state: AgentRunState::Starting,
            model: None,
            cancel_requested: false,
            last_turn_cancelled: false,
            idle_deadline: None,
            idle_keep_open: false,
            idle_paused_since: None,
            closing: false,
        });
        // Follow the stream from the moment the run is queued. Esc closes the
        // panel but leaves the run alive; `a` opens it again.
        self.open_agent_panel(task_id);
        self.pending_agent_request = Some(AgentRequest { agent, prepared });
        self.sync_active_agent_indicator();
    }

    /// The run the loop must launch, exactly once.
    pub fn take_agent_request(&mut self) -> Option<AgentRequest> {
        self.pending_agent_request.take()
    }

    /// The closed run the loop must reopen, exactly once.
    pub fn take_agent_resume(&mut self) -> Option<PreparedResume> {
        self.pending_agent_resume.take()
    }

    /// The session to cancel, exactly once.
    pub fn take_cancel_request(&mut self) -> Option<SessionId> {
        self.pending_cancel.take()
    }

    /// Validates the run selected in the panel and queues reopening its ACP
    /// session. Every refusal is a toast and leaves the panel unchanged.
    pub(crate) fn request_resume_selected(&mut self) {
        if self.pending_agent_resume.is_some() {
            return;
        }
        if self.active_run.is_some() {
            self.push_error("an agent session is already active; close it before reopening a run");
            return;
        }
        let Some(run_id) = self
            .agent_panel
            .as_ref()
            .and_then(|panel| panel.history.get(panel.selected_run))
            .and_then(|run| run.id)
        else {
            self.push_error("no run is selected in the history");
            return;
        };
        match runs::prepare_resume(self.repo.as_ref(), run_id, &self.agent_profiles) {
            Ok(prepared) => self.pending_agent_resume = Some(prepared),
            Err(error) => self.push_error(error.user_message()),
        }
    }

    /// A closed run was reopened: follow it live with its replayed history and
    /// an empty composer, keeping the persisted row terminal until the first
    /// follow-up.
    pub(crate) fn agent_session_resumed(
        &mut self,
        prepared: &PreparedResume,
        resumed: &ResumedRun,
    ) {
        let timeout = self.agent_idle_timeout;
        let now = (self.clock)();
        self.agents.remove(&resumed.session);
        self.active_run = Some(AgentRun {
            task_id: prepared.task_id,
            task_name: prepared.task_name.clone(),
            version_id: prepared.version_id,
            agent: prepared.agent.clone(),
            prompt: String::new(),
            session: Some(resumed.session.clone()),
            run_id: Some(prepared.run_id),
            turn: 0,
            queued: 0,
            state: AgentRunState::WaitingReply,
            model: resumed.model.clone(),
            cancel_requested: false,
            last_turn_cancelled: false,
            idle_deadline: if timeout.is_zero() {
                None
            } else {
                now.checked_add(timeout)
            },
            idle_keep_open: false,
            idle_paused_since: None,
            closing: false,
        });
        for notification in &resumed.replay {
            self.record_agent_event(AgentEvent {
                session: resumed.session.clone(),
                agent: prepared.agent.clone(),
                event: AcpEvent::Update(notification.clone()),
            });
        }
        self.agents
            .entry(resumed.session.clone())
            .or_insert_with(|| AgentActivity {
                agent: prepared.agent.clone(),
                output: "[agent] ".to_string(),
                ..AgentActivity::default()
            });
        self.agent_drafts.remove(&prepared.task_id);
        if self
            .agent_panel
            .as_ref()
            .is_some_and(|panel| panel.task_id == prepared.task_id)
        {
            self.refresh_agent_panel(prepared.task_id);
        } else {
            self.open_agent_panel(prepared.task_id);
        }
        if let Some(panel) = self.agent_panel.as_mut() {
            panel.show_live = true;
            panel.history_open = false;
            panel.cleanup = None;
            panel.scroll = 0;
            panel.input_focused = false;
        }
        self.sync_active_agent_indicator();
        self.push_success(format!(
            "Agent {} reopened run #{}",
            prepared.agent, prepared.run_id
        ));
        if let Some(warning) = &resumed.warning {
            self.push_info(warning.clone());
        }
    }

    /// Reopening failed: report it and leave the panel showing persisted
    /// history, with no live session and no changes to the row or worktree.
    pub(crate) fn agent_resume_failed(&mut self, message: impl Into<String>) {
        self.push_error(message.into());
        self.sync_active_agent_indicator();
    }

    /// A follow-up could not reopen the persisted row: the session stays open
    /// and idle so the user can retry, with the error as a toast.
    pub(crate) fn agent_follow_up_rejected(&mut self, message: impl Into<String>) {
        self.push_error(message.into());
        let timeout = self.agent_idle_timeout;
        let now = (self.clock)();
        if let Some(run) = self.active_run.as_mut() {
            run.state = AgentRunState::WaitingReply;
            run.cancel_requested = false;
            run.last_turn_cancelled = false;
            run.idle_keep_open = false;
            run.idle_paused_since = None;
            run.idle_deadline = if timeout.is_zero() {
                None
            } else {
                now.checked_add(timeout)
            };
            run.closing = false;
        }
        self.sync_active_agent_indicator();
    }

    /// The session exists: the run moves from starting to running, or asks for
    /// the cancellation the user requested while the agent was starting.
    pub fn agent_session_started(&mut self, session: SessionId, model: Option<String>) {
        let Some(run) = self.active_run.as_mut() else {
            return;
        };
        run.session = Some(session.clone());
        run.model = model;
        if run.cancel_requested {
            run.state = AgentRunState::Cancelling;
            self.pending_cancel = Some(session.clone());
        } else {
            run.state = AgentRunState::Running;
        }
        let prompt = run.prompt.clone();
        let agent = run.agent.clone();
        let task_id = run.task_id;
        let activity = self.agents.entry(session).or_insert_with(|| AgentActivity {
            agent,
            output: "[agent] ".to_string(),
            ..AgentActivity::default()
        });
        push_message(activity, Actor::Pmp, MessageKind::Message, &prompt);
        // The run row exists now: reload the panel history so the header can
        // show the run id and its worktree while the session is live.
        self.refresh_agent_panel(task_id);
        self.sync_active_agent_indicator();
    }

    /// Opens the model picker for a session that has not sent its prompt yet.
    pub fn request_model_choice(&mut self, session: SessionId, picker: ModelPicker) {
        let Some(run) = self.active_run.as_mut() else {
            return;
        };
        run.session = Some(session.clone());
        run.state = AgentRunState::ChoosingModel;
        self.model_picker = Some(ModelPickerState {
            session,
            agent: run.agent.clone(),
            task_id: Some(run.task_id),
            choices: picker.choices,
            selected: 0,
        });
    }

    /// Opens the model picker for a form assistant that has not sent its
    /// first prompt yet.
    pub fn request_assistant_model_choice(&mut self, session: SessionId, picker: ModelPicker) {
        let Some(assistant) = self.assistant.as_mut() else {
            return;
        };
        assistant.session = Some(session.clone());
        assistant.state = crate::screens::components::assistant::AssistantState::ChoosingModel;
        self.model_picker = Some(ModelPickerState {
            session,
            agent: assistant.agent.clone(),
            task_id: None,
            choices: picker.choices,
            selected: 0,
        });
    }

    /// The open model picker, for the render pass.
    pub fn model_picker(&self) -> Option<&ModelPickerState> {
        self.model_picker.as_ref()
    }

    /// The model choice the loop must apply, exactly once.
    pub fn take_model_choice(&mut self) -> Option<(SessionId, Option<String>)> {
        self.pending_model_choice.take()
    }

    /// Choosing or applying a model failed before the prompt: report it and
    /// leave the panel showing the persisted history.
    pub fn agent_model_failed(&mut self, message: impl Into<String>) {
        self.push_error(message.into());
        self.model_picker = None;
        self.pending_model_choice = None;
        let Some(run) = self.active_run.take() else {
            return;
        };
        if let Some(session) = run.session.clone() {
            self.drop_permissions_for(&session);
            self.agents.remove(&session);
        }
        self.refresh_agent_panel(run.task_id);
        self.sync_active_agent_indicator();
    }

    /// The model was applied and the first turn is starting.
    pub fn agent_model_selected(&mut self, session: &SessionId, model: Option<String>) {
        if self
            .assistant
            .as_ref()
            .is_some_and(|assistant| assistant.session.as_ref() == Some(session))
        {
            self.assistant_model_selected(session, model);
            return;
        }
        if let Some(run) = self.active_run.as_mut()
            && run.session.as_ref() == Some(session)
        {
            run.model = model;
            run.state = AgentRunState::Starting;
        }
    }

    /// The launch failed before a session existed: clear the run and report it.
    pub fn agent_start_failed(&mut self, message: impl Into<String>) {
        self.active_run = None;
        self.pending_agent_request = None;
        self.model_picker = None;
        self.sync_active_agent_indicator();
        self.push_error(message.into());
    }

    /// Cancelling failed. The run stays visible: the turn may end on its own.
    pub fn agent_cancel_failed(&mut self, message: impl Into<String>) {
        self.push_error(message.into());
    }

    /// The session started a turn, either the first one or a follow-up.
    pub fn agent_turn_started(&mut self, started: &AgentTurnStarted) {
        let Some(run) = self.active_run.as_mut() else {
            return;
        };
        if run.session.as_ref() != Some(&started.session) {
            return;
        }
        run.turn = started.turn;
        run.state = AgentRunState::Running;
        run.cancel_requested = false;
        run.last_turn_cancelled = false;
        run.idle_deadline = None;
        run.idle_keep_open = false;
        run.idle_paused_since = None;
        run.closing = false;
        if started.turn > 1 {
            // The queue drains one follow-up per turn.
            run.queued = run.queued.saturating_sub(1);
        }
        self.sync_active_agent_indicator();
    }

    /// Whether the live session accepts a follow-up now.
    pub fn can_reply(&self) -> bool {
        self.active_run.as_ref().is_some_and(|run| {
            run.session.is_some() && run.state != AgentRunState::Finished && !run.closing
        })
    }

    /// Handles the keys of the focused follow-up box. Returns `true` when the
    /// key was consumed.
    fn handle_follow_up_input(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        if modifiers != KeyModifiers::NONE && modifiers != KeyModifiers::SHIFT {
            return false;
        }
        let Some(panel) = self.agent_panel.as_mut() else {
            return false;
        };
        match code {
            KeyCode::Esc => {
                panel.input_focused = false;
            }
            KeyCode::Enter => {
                self.submit_follow_up();
            }
            KeyCode::Backspace => {
                if panel.input_cursor > 0 {
                    let start = byte_index(&panel.input, panel.input_cursor - 1);
                    let end = byte_index(&panel.input, panel.input_cursor);
                    panel.input.replace_range(start..end, "");
                    panel.input_cursor -= 1;
                }
            }
            KeyCode::Delete => {
                if panel.input_cursor < panel.input.chars().count() {
                    let start = byte_index(&panel.input, panel.input_cursor);
                    let end = byte_index(&panel.input, panel.input_cursor + 1);
                    panel.input.replace_range(start..end, "");
                }
            }
            KeyCode::Left => panel.input_cursor = panel.input_cursor.saturating_sub(1),
            KeyCode::Right => {
                panel.input_cursor = (panel.input_cursor + 1).min(panel.input.chars().count());
            }
            KeyCode::Home => panel.input_cursor = 0,
            KeyCode::End => panel.input_cursor = panel.input.chars().count(),
            KeyCode::Char(character) => {
                let at = byte_index(&panel.input, panel.input_cursor);
                panel.input.insert(at, character);
                panel.input_cursor += 1;
            }
            _ => {}
        }
        true
    }

    /// Takes the draft of the follow-up box and asks the loop to send it. It is
    /// queued while the agent works and starts a turn when the session is idle.
    fn submit_follow_up(&mut self) {
        let Some(panel) = self.agent_panel.as_mut() else {
            return;
        };
        let text = panel.input.trim().to_string();
        if text.is_empty() {
            return;
        }
        let Some(run) = self.active_run.as_ref() else {
            return;
        };
        if run.closing || run.state == AgentRunState::Finished {
            return;
        }
        let Some(session) = run.session.clone() else {
            return;
        };
        let busy = run.state.is_busy();
        let agent = run.agent.clone();
        panel.input.clear();
        panel.input_cursor = 0;
        panel.input_focused = false;
        self.push_user_message(&session, &agent, &text);
        if let Some(run) = self.active_run.as_mut() {
            run.cancel_requested = false;
            run.last_turn_cancelled = false;
            run.idle_deadline = None;
            run.idle_keep_open = false;
            run.idle_paused_since = None;
            if busy {
                run.queued += 1;
            } else {
                run.state = AgentRunState::Running;
            }
        }
        self.pending_follow_up = Some((session, text));
    }

    /// Adds the user's message to the live output so the conversation shows
    /// who said what.
    fn push_user_message(&mut self, session: &SessionId, agent: &str, text: &str) {
        let activity = self
            .agents
            .entry(session.clone())
            .or_insert_with(|| AgentActivity {
                agent: agent.to_string(),
                output: "[agent] ".to_string(),
                ..AgentActivity::default()
            });
        append_output(activity, &format!("\n\n[user] {text}\n\n[agent] "));
        push_message(activity, Actor::User, MessageKind::Message, text);
    }

    /// Saves the panel draft so closing it never discards what the user typed.
    fn close_agent_panel(&mut self) {
        let Some(panel) = self.agent_panel.take() else {
            return;
        };
        if panel.input.is_empty() {
            self.agent_drafts.remove(&panel.task_id);
        } else {
            self.agent_drafts.insert(
                panel.task_id,
                AgentDraft {
                    text: panel.input,
                    cursor: panel.input_cursor,
                },
            );
        }
    }

    /// The follow-up the loop must send, exactly once.
    pub fn take_follow_up(&mut self) -> Option<(SessionId, String)> {
        self.pending_follow_up.take()
    }

    /// Asks the loop to close the live session without closing the panel.
    pub(crate) fn request_session_close(&mut self) {
        let Some(session) = self.active_run.as_ref().and_then(|run| run.session.clone()) else {
            return;
        };
        if let Some(run) = self.active_run.as_mut() {
            run.closing = true;
            run.idle_deadline = None;
            run.idle_paused_since = None;
        }
        self.pending_session_close = Some(session);
    }

    /// The session the loop must close, exactly once.
    pub fn take_session_close(&mut self) -> Option<SessionId> {
        self.pending_session_close.take()
    }

    /// The loop found nothing to close: the session had already ended, so the
    /// run is cleared and a queued task may start. Closing twice is safe.
    pub fn agent_session_missing(&mut self, session: &SessionId) {
        if self
            .active_run
            .as_ref()
            .is_none_or(|run| run.session.as_ref() != Some(session))
        {
            return;
        }
        let task_id = self.active_run.as_ref().map(|run| run.task_id);
        self.active_run = None;
        self.agents.remove(session);
        self.drop_permissions_for(session);
        self.sync_active_agent_indicator();
        if let Some(task_id) = task_id {
            self.agent_drafts.remove(&task_id);
            self.refresh_agent_panel(task_id);
        }
        self.apply_pending_done();
        self.launch_pending_after_close();
    }

    /// The follow-up could not be sent: the session is gone or closed, so the
    /// run is cleared and the panel reloads its history.
    pub fn agent_follow_up_failed(&mut self, message: impl Into<String>) {
        self.push_error(message.into());
        let Some(run) = self.active_run.take() else {
            return;
        };
        if let Some(session) = run.session.clone() {
            self.drop_permissions_for(&session);
            self.agents.remove(&session);
        }
        self.agent_drafts.remove(&run.task_id);
        self.sync_active_agent_indicator();
        self.refresh_agent_panel(run.task_id);
        if let Some(panel) = self.agent_panel.as_mut() {
            panel.input.clear();
            panel.input_cursor = 0;
            panel.input_focused = false;
        }
    }

    /// The loop closed the session after the user asked for it.
    pub fn agent_session_closed(&mut self, closed: &AgentSessionClosed) {
        if self
            .active_run
            .as_ref()
            .is_some_and(|run| run.task_id != closed.task_id)
        {
            return;
        }
        self.active_run = None;
        self.model_picker = None;
        self.drop_permissions_for(&closed.session);
        self.agents.remove(&closed.session);
        self.agent_drafts.remove(&closed.task_id);
        self.sync_active_agent_indicator();
        self.refresh_agent_panel(closed.task_id);
        if let Some(panel) = self.agent_panel.as_mut() {
            panel.input.clear();
            panel.input_cursor = 0;
            panel.input_focused = false;
        }
        if let Some(error) = &closed.finish_error {
            // The process is gone but the run row is still open: do not claim
            // the close succeeded, and do not apply a deferred `done`.
            self.pending_done_after_close = None;
            self.push_error(format!(
                "The agent process closed but its run could not be finished: {error}. \
                 The task status was not changed."
            ));
            return;
        }
        self.apply_pending_done();
        self.launch_pending_after_close();
        self.push_success(closed.summary.clone());
    }

    /// Asks whether to clean up the selected run's worktree. Runs still in
    /// progress and runs without a worktree are explained instead.
    fn open_cleanup_prompt(&mut self) {
        let Some(run) = self
            .agent_panel
            .as_ref()
            .and_then(|panel| panel.history.get(panel.selected_run).cloned())
        else {
            return;
        };
        let run_id = run.id.unwrap_or_default();
        if self.has_active_session_for_run(run_id) {
            self.push_error(format!(
                "run #{run_id} still has an open agent session; close it before cleaning up"
            ));
            return;
        }
        let Some(workspace) = run.workspace.as_ref() else {
            self.push_error(format!(
                "run #{run_id} has no isolated worktree to clean up"
            ));
            return;
        };
        if run.status == AgentRunStatus::Running {
            self.push_error(format!(
                "run #{run_id} is still running; cancel it before cleaning up"
            ));
            return;
        }
        if workspace.state == CleanupState::BranchRemoved {
            self.push_success(format!("run #{run_id} is already cleaned up"));
            return;
        }
        let delete_branch = workspace.state == CleanupState::Removed;
        let text = cleanup_question(run_id, &workspace.branch, workspace.state, delete_branch);
        if let Some(panel) = self.agent_panel.as_mut() {
            panel.cleanup = Some(CleanupPrompt {
                run_id,
                delete_branch,
                discard: false,
                text,
            });
        }
    }

    /// Keys of the cleanup question: `y` confirms, `b` toggles the branch and
    /// `n` or `Esc` keeps everything. Other keys are ignored while it is open.
    fn handle_cleanup_key(&mut self, code: KeyCode) {
        let Some(prompt) = self
            .agent_panel
            .as_ref()
            .and_then(|panel| panel.cleanup.clone())
        else {
            return;
        };
        match code {
            KeyCode::Char('y') | KeyCode::Enter => self.confirm_cleanup(prompt),
            KeyCode::Char('b')
                if !prompt.discard
                    && self.cleanup_state_of(prompt.run_id) != CleanupState::Removed =>
            {
                let delete_branch = !prompt.delete_branch;
                let state = self.cleanup_state_of(prompt.run_id);
                let branch = self.branch_of(prompt.run_id);
                let text = cleanup_question(prompt.run_id, &branch, state, delete_branch);
                if let Some(panel) = self.agent_panel.as_mut()
                    && let Some(open) = panel.cleanup.as_mut()
                {
                    open.delete_branch = delete_branch;
                    open.text = text;
                }
            }
            KeyCode::Char('n') | KeyCode::Esc => {
                if let Some(panel) = self.agent_panel.as_mut() {
                    panel.cleanup = None;
                }
            }
            _ => {}
        }
    }

    /// Runs the cleanup the user confirmed. A refusal for uncommitted work or
    /// unmerged commits keeps the question open with the explicit discard step.
    fn confirm_cleanup(&mut self, prompt: CleanupPrompt) {
        if self.has_active_session_for_run(prompt.run_id) {
            if let Some(panel) = self.agent_panel.as_mut() {
                panel.cleanup = None;
            }
            self.push_error(format!(
                "run #{} still has an open agent session; close it before cleaning up",
                prompt.run_id
            ));
            return;
        }
        let options = CleanupOptions {
            delete_branch: prompt.delete_branch,
            discard_changes: prompt.discard,
            discard_commits: prompt.discard && prompt.delete_branch,
        };
        match runs::cleanup(self.repo.as_ref(), prompt.run_id, options) {
            Ok(run) => {
                if let Some(panel) = self.agent_panel.as_mut() {
                    panel.cleanup = None;
                }
                let state = run.workspace.as_ref().map(|workspace| workspace.state);
                let message = match state {
                    Some(CleanupState::BranchRemoved) => {
                        format!("Run #{} removed its worktree and branch", prompt.run_id)
                    }
                    _ => format!(
                        "Run #{} removed its worktree; the branch keeps the commits",
                        prompt.run_id
                    ),
                };
                self.push_success(message);
                if let Some(task_id) = self.agent_panel.as_ref().map(|panel| panel.task_id) {
                    self.refresh_agent_panel(task_id);
                }
            }
            Err(AppError::ConfirmationRequired { message, .. }) => {
                let text = format!("{message} y discard and continue · n keep");
                if let Some(panel) = self.agent_panel.as_mut()
                    && let Some(open) = panel.cleanup.as_mut()
                {
                    open.discard = true;
                    open.text = text;
                }
            }
            Err(error) => {
                if let Some(panel) = self.agent_panel.as_mut() {
                    panel.cleanup = None;
                }
                self.push_error(error.user_message());
            }
        }
    }

    /// Whether the selected persisted run is the live session currently open.
    fn has_active_session_for_run(&self, run_id: i64) -> bool {
        self.active_run
            .as_ref()
            .is_some_and(|run| run.session.is_some() && run.run_id == Some(run_id))
    }

    /// The workspace state of a run in the open panel.
    fn cleanup_state_of(&self, run_id: i64) -> CleanupState {
        self.agent_panel
            .as_ref()
            .and_then(|panel| panel.history.iter().find(|run| run.id == Some(run_id)))
            .and_then(|run| run.workspace.as_ref())
            .map_or(CleanupState::Retained, |workspace| workspace.state)
    }

    /// The branch of a run in the open panel, empty when it has none.
    fn branch_of(&self, run_id: i64) -> String {
        self.agent_panel
            .as_ref()
            .and_then(|panel| panel.history.iter().find(|run| run.id == Some(run_id)))
            .and_then(|run| run.workspace.as_ref())
            .map(|workspace| workspace.branch.clone())
            .unwrap_or_default()
    }

    /// Keys of the run history overlay. Enter loads the selected transcript
    /// into the chat, `c` opens the existing cleanup confirmation, `E` opens
    /// the selected run's worktree in the external editor and Esc closes only
    /// the overlay.
    fn handle_history_overlay_key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        let mut open_transcript = false;
        let mut open_cleanup = false;
        let mut open_editor = false;
        let mut open_resume = false;
        if let Some(panel) = self.agent_panel.as_mut() {
            match code {
                KeyCode::Esc | KeyCode::Char('h') => panel.history_open = false,
                KeyCode::Up | KeyCode::Char('k') => {
                    panel.selected_run = panel.selected_run.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    panel.selected_run =
                        (panel.selected_run + 1).min(panel.history.len().saturating_sub(1));
                }
                KeyCode::PageUp => {
                    panel.selected_run = panel.selected_run.saturating_sub(10);
                }
                KeyCode::PageDown => {
                    panel.selected_run =
                        (panel.selected_run + 10).min(panel.history.len().saturating_sub(1));
                }
                KeyCode::Enter if panel.history.get(panel.selected_run).is_some() => {
                    panel.history_open = false;
                    panel.show_live = false;
                    panel.scroll = 0;
                    panel.transcript = None;
                    open_transcript = true;
                }
                KeyCode::Char('r')
                    if matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
                        && panel.history.get(panel.selected_run).is_some() =>
                {
                    panel.history_open = false;
                    open_resume = true;
                }
                KeyCode::Char('c') => {
                    panel.history_open = false;
                    open_cleanup = true;
                }
                KeyCode::Char('E')
                    if matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
                {
                    open_editor = true;
                }
                _ => {}
            }
        }
        if open_transcript {
            self.load_selected_transcript();
        }
        if open_cleanup {
            self.open_cleanup_prompt();
        }
        if open_editor {
            self.open_agent_worktree();
        }
        if open_resume {
            self.request_resume_selected();
        }
    }

    /// Handles the picker and the global cancel shortcut. Returns `true` when
    /// the key was consumed and must not reach the screen.
    pub fn handle_agent_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        let handled = self.handle_agent_key_inner(code, modifiers);
        if handled {
            self.sync_active_agent_indicator();
        }
        handled
    }

    fn handle_agent_key_inner(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        // The form assistant is the topmost modal: it handles its own keys,
        // except while the model picker is above it.
        if self.assistant.is_some() && self.model_picker.is_none() {
            return false;
        }
        // An open permission dialog takes every key except Ctrl+x, which still
        // cancels the run (and with it the requests the agent is waiting on).
        let cancel_run = code == KeyCode::Char('x') && modifiers == KeyModifiers::CONTROL;
        if !self.permission_queue.is_empty() && !cancel_run {
            self.handle_permission_key(code);
            return true;
        }
        if self.model_picker.is_some() {
            if cancel_run {
                self.model_picker = None;
                self.request_session_close();
            } else {
                self.handle_model_picker_key(code);
            }
            return true;
        }
        if self.agent_confirmation.is_some() {
            self.handle_agent_confirmation_key(code);
            return true;
        }
        if self.agent_picker.is_some() {
            self.handle_picker_key(code);
            return true;
        }
        if self.agent_panel.is_some() {
            let cancel_run = code == KeyCode::Char('x') && modifiers == KeyModifiers::CONTROL;
            if !cancel_run
                && self
                    .agent_panel
                    .as_ref()
                    .is_some_and(|panel| panel.cleanup.is_some())
            {
                self.handle_cleanup_key(code);
                return true;
            }
            if !cancel_run {
                if self
                    .agent_panel
                    .as_ref()
                    .is_some_and(|panel| panel.history_open)
                {
                    self.handle_history_overlay_key(code, modifiers);
                    return true;
                }
                if self
                    .agent_panel
                    .as_ref()
                    .is_some_and(|panel| panel.input_focused)
                    && self.handle_follow_up_input(code, modifiers)
                {
                    return true;
                }
                if code == KeyCode::Char('r')
                    && modifiers == KeyModifiers::NONE
                    && self
                        .agent_panel
                        .as_ref()
                        .is_some_and(|panel| !panel.show_live && !panel.history_open)
                {
                    self.request_resume_selected();
                    return true;
                }
                if code == KeyCode::Char('y') && modifiers == KeyModifiers::NONE {
                    let awaiting_task = self
                        .agent_panel
                        .as_ref()
                        .filter(|panel| panel.show_live)
                        .map(|panel| panel.task_id)
                        .filter(|&task_id| self.is_awaiting_review(task_id));
                    if let Some(task_id) = awaiting_task {
                        self.accept_awaiting_task(task_id);
                        return true;
                    }
                }
                if code == KeyCode::Char('d') && modifiers == KeyModifiers::CONTROL {
                    self.request_session_close();
                    return true;
                }
                if code == KeyCode::Char('o')
                    && modifiers == KeyModifiers::NONE
                    && self
                        .active_run
                        .as_ref()
                        .is_some_and(|run| run.state == AgentRunState::WaitingReply && !run.closing)
                {
                    if let Some(run) = self.active_run.as_mut() {
                        run.idle_keep_open = true;
                        run.idle_deadline = None;
                        run.idle_paused_since = None;
                    }
                    return true;
                }
                if code == KeyCode::Char('i')
                    && modifiers == KeyModifiers::NONE
                    && self.can_reply()
                    && let Some(panel) = self.agent_panel.as_mut()
                {
                    panel.input_focused = true;
                    panel.show_live = true;
                    panel.scroll = 0;
                    return true;
                }
                if code == KeyCode::Char('h')
                    && modifiers == KeyModifiers::NONE
                    && let Some(panel) = self.agent_panel.as_mut()
                {
                    panel.history_open = true;
                    return true;
                }
                if code == KeyCode::Char('E')
                    && matches!(modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
                {
                    self.open_agent_worktree();
                    return true;
                }
                if matches!(code, KeyCode::Esc | KeyCode::Char('a')) {
                    self.close_agent_panel();
                    return true;
                }
                if let Some(panel) = self.agent_panel.as_mut() {
                    match code {
                        KeyCode::Char('t') => {
                            panel.show_thinking = !panel.show_thinking;
                            // The filtered text has a different length; the
                            // tail is the only sane position after a toggle.
                            panel.scroll = 0;
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            panel.scroll = panel.scroll.saturating_add(1);
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            panel.scroll = panel.scroll.saturating_sub(1);
                        }
                        KeyCode::PageUp => {
                            panel.scroll = panel.scroll.saturating_add(10);
                        }
                        KeyCode::PageDown => {
                            panel.scroll = panel.scroll.saturating_sub(10);
                        }
                        KeyCode::End => panel.scroll = 0,
                        KeyCode::Char('l')
                            if self
                                .active_run
                                .as_ref()
                                .is_some_and(|run| run.task_id == panel.task_id) =>
                        {
                            panel.show_live = true;
                            panel.scroll = 0;
                        }
                        _ => {}
                    }
                }
                return true;
            }
        }
        if self.agent_panel.is_none()
            && code == KeyCode::Char('o')
            && modifiers == KeyModifiers::NONE
            && self
                .active_run
                .as_ref()
                .is_some_and(|run| run.state == AgentRunState::WaitingReply && !run.closing)
        {
            if let Some(run) = self.active_run.as_mut() {
                run.idle_keep_open = true;
                run.idle_deadline = None;
                run.idle_paused_since = None;
            }
            return true;
        }
        // A waiting session can be closed from anywhere, not only inside the
        // detail: the strip advertises it and the task list keeps the shortcut.
        if self.agent_panel.is_none()
            && code == KeyCode::Char('d')
            && modifiers == KeyModifiers::CONTROL
            && self
                .active_run
                .as_ref()
                .is_some_and(|run| run.state == AgentRunState::WaitingReply && !run.closing)
        {
            self.request_session_close();
            return true;
        }
        let Some(run) = self.active_run.as_mut() else {
            return false;
        };
        if code != KeyCode::Char('x') || modifiers != KeyModifiers::CONTROL {
            return false;
        }
        if run.state != AgentRunState::Cancelling {
            run.cancel_requested = true;
            run.state = AgentRunState::Cancelling;
            if let Some(session) = &run.session {
                self.pending_cancel = Some(session.clone());
            }
        }
        let session = self.active_run.as_ref().and_then(|run| run.session.clone());
        if let Some(session) = session {
            self.drop_permissions_for(&session);
        }
        true
    }

    /// Answers a permission request from the allowlist, or queues it for the
    /// dialog. Called once per request by the loop.
    pub fn record_permission_ask(&mut self, ask: PermissionAsk) {
        if self
            .allowlist
            .allows(ask.project_id, &ask.agent, &ask.request.tool_kind)
        {
            self.resolve_permission(ask, Decision::AllowOnce);
            return;
        }
        if let Some(run) = self.active_run.as_mut()
            && run.session.as_ref() == Some(&ask.session)
        {
            run.state = AgentRunState::WaitingPermission;
        }
        self.permission_queue.push_back(ask);
    }

    /// The open permission dialog, for the render pass.
    pub fn permission_dialog(&self) -> Option<PermissionDialog<'_>> {
        let ask = self.permission_queue.front()?;
        Some(PermissionDialog {
            agent: &ask.agent,
            task_id: ask.task_id,
            title: &ask.request.title,
            tool_kind: &ask.request.tool_kind,
            selected: self.permission_selected,
            waiting: self.permission_queue.len() - 1,
        })
    }

    /// Number of standing "allow always" grants.
    pub fn allowlist_len(&self) -> usize {
        self.allowlist.len()
    }

    fn handle_permission_key(&mut self, code: KeyCode) {
        let decision = match code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.permission_selected = self.permission_selected.saturating_sub(1);
                return;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.permission_selected =
                    (self.permission_selected + 1).min(PERMISSION_CHOICES.len() - 1);
                return;
            }
            KeyCode::Enter => PERMISSION_DECISIONS[self.permission_selected],
            KeyCode::Char('o') => Decision::AllowOnce,
            KeyCode::Char('a') => Decision::AllowAlways,
            KeyCode::Char('d') | KeyCode::Esc => Decision::Deny,
            _ => return,
        };
        self.decide_permission(decision);
    }

    /// Answers the request at the front of the queue. "Allow always" stores a
    /// rule; when the allowlist is full the request is allowed once and the
    /// user is told why.
    fn decide_permission(&mut self, decision: Decision) {
        let Some(ask) = self.permission_queue.pop_front() else {
            return;
        };
        self.permission_selected = 0;
        let decision = match decision {
            Decision::AllowAlways => {
                let rule = Rule {
                    project_id: ask.project_id,
                    agent: ask.agent.clone(),
                    tool_kind: ask.request.tool_kind.clone(),
                };
                match self.allowlist.allow_always(rule) {
                    Ok(()) => Decision::AllowAlways,
                    Err(error) => {
                        self.push_error(error.user_message());
                        Decision::AllowOnce
                    }
                }
            }
            other => other,
        };
        self.resolve_permission(ask, decision);
    }

    /// Sends the answer to the waiting agent. The session transcript records
    /// the decision; the task notes stay free of operational noise.
    fn resolve_permission(&mut self, ask: PermissionAsk, decision: Decision) {
        ask.reply.send(Some(decision));
        if self
            .active_run
            .as_ref()
            .is_some_and(|run| run.session.as_ref() == Some(&ask.session))
        {
            let waiting = self
                .permission_queue
                .iter()
                .any(|queued| queued.session == ask.session);
            if let Some(run) = self.active_run.as_mut() {
                run.state = if waiting {
                    AgentRunState::WaitingPermission
                } else {
                    AgentRunState::Running
                };
            }
        }
    }

    /// Drops the queued requests of a session that is cancelled or finished.
    /// Dropping an ask drops its reply, so the agent's request is cancelled.
    fn drop_permissions_for(&mut self, session: &SessionId) {
        let before = self.permission_queue.len();
        self.permission_queue.retain(|ask| &ask.session != session);
        if self.permission_queue.len() != before {
            self.permission_selected = 0;
            if let Some(run) = self.active_run.as_mut()
                && run.session.as_ref() == Some(session)
                && run.state == AgentRunState::WaitingPermission
            {
                run.state = AgentRunState::Running;
            }
        }
    }

    fn handle_model_picker_key(&mut self, code: KeyCode) {
        enum Choice {
            None,
            Pick(usize),
            Cancel,
        }
        let action = {
            let Some(picker) = self.model_picker.as_mut() else {
                return;
            };
            match code {
                KeyCode::Up | KeyCode::Char('k') => {
                    picker.selected = picker.selected.saturating_sub(1);
                    Choice::None
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    picker.selected =
                        (picker.selected + 1).min(picker.choices.len().saturating_sub(1));
                    Choice::None
                }
                KeyCode::Enter => Choice::Pick(picker.selected),
                KeyCode::Esc => Choice::Cancel,
                _ => Choice::None,
            }
        };
        match action {
            Choice::None => {}
            Choice::Pick(selected) => {
                let Some(picker) = self.model_picker.take() else {
                    return;
                };
                let value = picker
                    .choices
                    .get(selected)
                    .and_then(|choice| choice.value.clone());
                if let Some(run) = self.active_run.as_mut()
                    && run.session.as_ref() == Some(&picker.session)
                {
                    run.state = AgentRunState::Starting;
                }
                if let Some(assistant) = self.assistant.as_mut()
                    && assistant.session.as_ref() == Some(&picker.session)
                {
                    assistant.state =
                        crate::screens::components::assistant::AssistantState::Starting;
                }
                self.pending_model_choice = Some((picker.session, value));
            }
            Choice::Cancel => {
                let Some(picker) = self.model_picker.take() else {
                    return;
                };
                if picker.task_id.is_none() {
                    self.pending_assistant_close = Some(picker.session);
                    self.assistant = None;
                } else {
                    self.request_session_close();
                }
            }
        }
    }

    fn handle_picker_key(&mut self, code: KeyCode) {
        let mut chosen = false;
        if let Some(picker) = self.agent_picker.as_mut() {
            match code {
                KeyCode::Up | KeyCode::Char('k') => {
                    picker.selected = picker.selected.saturating_sub(1);
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    picker.selected =
                        (picker.selected + 1).min(picker.agents.len().saturating_sub(1));
                }
                KeyCode::Enter => chosen = true,
                KeyCode::Esc => {
                    self.agent_picker = None;
                    return;
                }
                _ => {}
            }
        }
        if chosen
            && let Some(picker) = self.agent_picker.take()
            && let Some(agent) = picker.agents.get(picker.selected).cloned()
        {
            match picker.target {
                PickerTarget::Run(prepared) => self.queue_run(agent, *prepared),
                PickerTarget::Assistant { draft, prepared } => {
                    self.queue_assistant(agent, *draft, *prepared)
                }
            }
        }
    }

    /// Records one event from an agent session. Called once per event by the
    /// loop; the session is created on its first event.
    pub fn record_agent_event(&mut self, event: AgentEvent) {
        let AgentEvent {
            session,
            agent,
            event,
        } = event;
        let activity = self.agents.entry(session).or_insert_with(|| AgentActivity {
            agent,
            output: "[agent] ".to_string(),
            ..AgentActivity::default()
        });
        match event {
            AcpEvent::Update(notification) => {
                match &notification.update {
                    SessionUpdate::UsageUpdate { used, size, cost } => {
                        // An initial `used = 0` only announces the window size
                        // (when a session opens or changes model). It is not a
                        // consumption report: keep the indicator unset or the
                        // last known positive value of this session.
                        if *used > 0 {
                            activity.usage = Some(Usage {
                                used: *used,
                                size: *size,
                                cost: cost.clone(),
                            });
                        }
                    }
                    SessionUpdate::Plan { entries } => {
                        activity.plan = entries
                            .iter()
                            .map(|entry| PlanStep {
                                content: entry.content.clone(),
                                status: entry.status.clone(),
                            })
                            .collect();
                    }
                    SessionUpdate::ToolCall {
                        tool_call_id,
                        title,
                        kind,
                        status,
                        ..
                    } => upsert_tool(
                        activity,
                        tool_call_id,
                        title.as_deref(),
                        kind.as_ref().map(ToString::to_string).as_deref(),
                        status.as_ref().map(ToString::to_string).as_deref(),
                    ),
                    SessionUpdate::ToolCallUpdate {
                        tool_call_id,
                        title,
                        kind,
                        status,
                        ..
                    } => upsert_tool(
                        activity,
                        tool_call_id,
                        title.as_deref(),
                        kind.as_ref().map(ToString::to_string).as_deref(),
                        status.as_ref().map(ToString::to_string).as_deref(),
                    ),
                    _ => {}
                }
                if matches!(
                    &notification.update,
                    SessionUpdate::ToolCall { .. } | SessionUpdate::ToolCallUpdate { .. }
                ) {
                    close_thought(activity);
                }
                if let Some(text) = notification.text() {
                    append_output(activity, text);
                    let actor = match notification.update {
                        SessionUpdate::UserMessageChunk { .. } => Actor::User,
                        _ => Actor::Agent,
                    };
                    let kind = match notification.update {
                        SessionUpdate::AgentThoughtChunk { .. } => MessageKind::Thought,
                        _ => MessageKind::Message,
                    };
                    push_message(activity, actor, kind, text);
                }
            }
            AcpEvent::Unserved { .. } => {}
            AcpEvent::Closed { .. } => activity.closed = true,
        }
    }

    /// One turn ended. A successful, non-cancelled turn moves the task from
    /// `in_progress` to `in_review`; failures and cancellations leave it in
    /// progress. The session stays open for a follow-up unless the connection
    /// is gone, in which case the run is already finished by the registry.
    pub fn finish_agent_turn(&mut self, finished: &AgentTurnFinished) {
        self.drop_permissions_for(&finished.session);
        // A late event from a run that is no longer active must not clear the
        // live one.
        if self
            .active_run
            .as_ref()
            .is_none_or(|run| run.session.as_ref() != Some(&finished.session))
        {
            return;
        }
        // A successful, non-cancelled turn hands the task over for review;
        // failures and cancellations leave it in progress.
        let cancelled = self
            .active_run
            .as_ref()
            .is_some_and(|run| run.cancel_requested)
            || finished.outcome.is_cancelled();
        if matches!(
            finished.outcome,
            crate::tui::events::AgentRunOutcome::Finished(_)
        ) && !cancelled
            && let Err(error) = runs::mark_in_review(self.repo.as_ref(), finished.task_id)
        {
            tracing::warn!(%error, task = finished.task_id, "cannot mark the task in review");
        }
        if finished.session_closed {
            self.active_run = None;
            self.agents.remove(&finished.session);
            self.sync_active_agent_indicator();
            self.refresh_agent_panel(finished.task_id);
            self.agent_drafts.remove(&finished.task_id);
            if let Some(panel) = self.agent_panel.as_mut() {
                panel.input.clear();
                panel.input_cursor = 0;
                panel.input_focused = false;
            }
            self.apply_pending_done();
            self.launch_pending_after_close();
            match &finished.outcome {
                crate::tui::events::AgentRunOutcome::Failed(message) => {
                    self.push_error(message.clone());
                }
                _ => self.push_success(format!("Agent {} closed its session", finished.agent)),
            }
            return;
        }
        let timeout = self.agent_idle_timeout;
        let now = (self.clock)();
        if let Some(run) = self.active_run.as_mut() {
            run.run_id = Some(finished.run_id);
            run.turn = finished.turn;
            run.queued = finished.queued;
            run.cancel_requested = false;
            run.last_turn_cancelled = cancelled;
            run.state = AgentRunState::WaitingReply;
            run.idle_deadline = if timeout.is_zero() {
                None
            } else {
                now.checked_add(timeout)
            };
            run.idle_keep_open = false;
            run.idle_paused_since = None;
            run.closing = false;
        }
        self.sync_active_agent_indicator();
        self.refresh_agent_panel(finished.task_id);
        self.push_success(format!(
            "Agent {} finished turn {}; reply or close the session",
            finished.agent, finished.turn
        ));
    }

    /// The live agent activity, keyed by session.
    pub fn agent_activity(&self) -> &BTreeMap<SessionId, AgentActivity> {
        &self.agents
    }
}

/// The question shown for a cleanup: what goes, what stays, and the keys.
fn cleanup_question(run_id: i64, branch: &str, state: CleanupState, delete_branch: bool) -> String {
    if state == CleanupState::Removed {
        return format!("Delete branch {branch} of run #{run_id}? y confirm · n cancel");
    }
    if delete_branch {
        format!(
            "Remove worktree and branch {branch} of run #{run_id}? y confirm · b keep branch · n cancel"
        )
    } else {
        format!(
            "Remove the worktree of run #{run_id}; branch {branch} is kept. y confirm · b also delete branch · n cancel"
        )
    }
}

/// Adds or updates one tool call, keeping the most recent ones bounded.
fn upsert_tool(
    activity: &mut AgentActivity,
    id: &str,
    title: Option<&str>,
    kind: Option<&str>,
    status: Option<&str>,
) {
    if let Some(tool) = activity.tools.iter_mut().find(|tool| tool.id == id) {
        if let Some(title) = title {
            tool.title = title.to_string();
        }
        if let Some(kind) = kind {
            tool.kind = kind.to_string();
        }
        if let Some(status) = status {
            tool.status = status.to_string();
        }
        return;
    }
    activity.tools.push(ToolCallView {
        id: id.to_string(),
        title: title.unwrap_or("tool call").to_string(),
        kind: kind.unwrap_or("").to_string(),
        status: status.unwrap_or("pending").to_string(),
    });
    if activity.tools.len() > MAX_TOOLS {
        activity.tools.remove(0);
    }
}

/// Byte offset of a character index, clamped to the end of the string.
fn byte_index(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map_or(text.len(), |(index, _)| index)
}

/// Marks the end of a trailing thought when a tool call arrives, so the view
/// stops treating the agent as thinking while the tool runs. The marker carries
/// no text and is not displayed; the thought block is kept for the toggle.
fn close_thought(activity: &mut AgentActivity) {
    if activity
        .messages
        .last()
        .is_some_and(|message| message.kind == MessageKind::Thought)
    {
        activity.messages.push(Message {
            actor: Actor::System,
            kind: MessageKind::Event,
            text: String::new(),
        });
    }
}

/// Appends a message to the live conversation, merging consecutive chunks of
/// the same author and kind. The total size stays bounded like `output`.
fn push_message(activity: &mut AgentActivity, actor: Actor, kind: MessageKind, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = activity.messages.last_mut()
        && last.actor == actor
        && last.kind == kind
        && kind != MessageKind::Event
    {
        last.text.push_str(text);
    } else {
        activity.messages.push(Message {
            actor,
            kind,
            text: text.to_string(),
        });
    }
    trim_messages(activity);
}

/// Drops the oldest whole messages until the conversation fits the output cap.
fn trim_messages(activity: &mut AgentActivity) {
    while activity.messages.len() > 1
        && activity
            .messages
            .iter()
            .map(|m| m.text.len())
            .sum::<usize>()
            > MAX_OUTPUT_BYTES
    {
        activity.messages.remove(0);
    }
    if let Some(first) = activity.messages.first_mut()
        && first.text.len() > MAX_OUTPUT_BYTES
    {
        let mut cut = first.text.len() - MAX_OUTPUT_BYTES;
        while cut < first.text.len() && !first.text.is_char_boundary(cut) {
            cut += 1;
        }
        first.text.drain(..cut);
    }
}

/// Appends streamed text to the panel output, dropping the oldest bytes when
/// the cap is reached. It never splits a UTF-8 character.
fn append_output(activity: &mut AgentActivity, text: &str) {
    activity.output.push_str(text);
    if activity.output.len() > MAX_OUTPUT_BYTES {
        let mut cut = activity.output.len() - MAX_OUTPUT_BYTES;
        while cut < activity.output.len() && !activity.output.is_char_boundary(cut) {
            cut += 1;
        }
        activity.output.drain(..cut);
    }
}
