// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! TUI state of the form assistant (C20).
//!
//! The conversation lives over the active form; the form itself keeps its
//! draft. The agent only produces text and a validated proposal, and applying
//! it copies fields into the form, where the normal save shortcut and the
//! existing validations still run.

use std::path::Path;

use crossterm::event::{KeyCode, KeyModifiers};

use crate::application::assistant::{
    self as core, Change, FormDraft, FormKind, PreparedAssistant, Proposal,
};
use crate::screens::components::assistant::{
    AssistantState, AssistantView, ChangeView, MessageRole, MessageView, ProposalView,
};
use crate::tui::assistant::StartedAssistant;
use crate::tui::events::AssistantEvent;

use super::App;

/// Largest streamed answer kept in the modal, in bytes.
const MAX_STREAMING_BYTES: usize = 32 * 1024;
/// Upper bound of conversation messages kept.
const MAX_MESSAGES: usize = 200;

/// One validated proposal, cached with the changes it would apply so the
/// render only borrows stored strings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredProposal {
    pub proposal: Proposal,
    pub summary: Option<String>,
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssistantMessage {
    pub role: MessageRole,
    pub text: String,
}

/// The open assistant modal for the active form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormAssistant {
    pub title: &'static str,
    pub agent: String,
    pub model: Option<String>,
    pub session: Option<crate::acp::SessionId>,
    pub state: AssistantState,
    pub turn: u32,
    pub messages: Vec<AssistantMessage>,
    pub streaming: String,
    pub proposal: Option<StoredProposal>,
    pub error: Option<String>,
    pub proposal_error: Option<String>,
    pub input: String,
    pub cursor: usize,
    pub scroll: usize,
    /// The draft as it was when the conversation started, for the diff.
    pub base: FormDraft,
    /// Esc arrived before the session existed; close it as soon as it starts.
    cancel_requested: bool,
}

/// Everything the loop needs to launch one assistant session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssistantRequest {
    pub agent: String,
    pub draft: FormDraft,
    pub prepared: PreparedAssistant,
}

/// A key the modal asked its owner to perform after releasing its borrow.
enum KeyAction {
    None,
    Close,
    Send(crate::acp::SessionId, String),
    Apply,
}

impl App {
    /// The open assistant, for rendering and tests.
    pub fn assistant(&self) -> Option<&FormAssistant> {
        self.assistant.as_ref()
    }

    /// Everything the modal render needs, borrowing the live state.
    pub fn assistant_view(&self) -> Option<AssistantView<'_>> {
        let assistant = self.assistant.as_ref()?;
        let proposal = assistant.proposal.as_ref().map(|stored| ProposalView {
            summary: stored.summary.as_deref(),
            changes: stored
                .changes
                .iter()
                .map(|change| ChangeView {
                    field: change.field,
                    before: &change.before,
                    after: &change.after,
                })
                .collect(),
        });
        Some(AssistantView {
            title: assistant.title,
            agent: &assistant.agent,
            model: assistant.model.as_deref(),
            state: assistant.state,
            turn: assistant.turn,
            messages: assistant
                .messages
                .iter()
                .map(|message| MessageView {
                    role: message.role,
                    text: &message.text,
                })
                .collect(),
            streaming: &assistant.streaming,
            proposal,
            error: assistant
                .proposal_error
                .as_deref()
                .or(assistant.error.as_deref()),
            input: &assistant.input,
            cursor: assistant.cursor,
            scroll: assistant.scroll,
        })
    }

    /// Opens the assistant for `draft`: validates/builds the prompt, asks for
    /// an agent profile when several are configured, and leaves the form
    /// untouched.
    pub(crate) fn request_form_assistance(&mut self, draft: FormDraft) {
        if self.assistant.is_some() || self.agent_picker.is_some() {
            return;
        }
        let fallback = self.default_working_dir.as_deref().map(Path::new);
        let prepared = match core::prepare(self.repo.as_ref(), &draft, fallback) {
            Ok(prepared) => prepared,
            Err(error) => {
                self.push_error(error.user_message());
                return;
            }
        };
        let agents: Vec<String> = self.agent_profiles.keys().cloned().collect();
        match agents.len() {
            0 => self.push_error(
                "no agent profiles are configured; run 'pmp agents setup' or add an \
                 [agents.<name>] entry to config.toml",
            ),
            1 => {
                let agent = agents[0].clone();
                self.queue_assistant(agent, draft, prepared);
            }
            _ => {
                self.agent_picker = Some(super::agents::AgentPicker {
                    target: super::agents::PickerTarget::Assistant {
                        draft: Box::new(draft),
                        prepared: Box::new(prepared),
                    },
                    agents,
                    selected: 0,
                });
            }
        }
    }

    /// Creates the modal and queues the launch for the loop.
    pub(crate) fn queue_assistant(
        &mut self,
        agent: String,
        draft: FormDraft,
        prepared: PreparedAssistant,
    ) {
        self.agent_picker = None;
        let kind = draft.kind();
        self.assistant = Some(FormAssistant {
            title: draft.title(),
            agent: agent.clone(),
            model: None,
            session: None,
            state: AssistantState::Starting,
            turn: 0,
            messages: vec![AssistantMessage {
                role: MessageRole::Notice,
                text: format!(
                    "Ask the agent for help with this {}. Nothing is created until you \
                     apply the proposal and save the form.",
                    kind.as_str()
                ),
            }],
            streaming: String::new(),
            proposal: None,
            error: None,
            proposal_error: None,
            input: String::new(),
            cursor: 0,
            scroll: 0,
            base: draft.clone(),
            cancel_requested: false,
        });
        self.pending_assistant_request = Some(AssistantRequest {
            agent,
            draft,
            prepared,
        });
    }

    pub fn take_assistant_request(&mut self) -> Option<AssistantRequest> {
        self.pending_assistant_request.take()
    }

    /// The session exists. It starts with the selected model or, when the
    /// agent announced several, shows the model picker first.
    pub fn assistant_session_started(&mut self, started: &StartedAssistant) {
        let Some(assistant) = self.assistant.as_mut() else {
            return;
        };
        assistant.session = Some(started.session.clone());
        assistant.model.clone_from(&started.model);
        assistant.state = AssistantState::Starting;
        if assistant.cancel_requested {
            self.pending_assistant_close = Some(started.session.clone());
            self.assistant = None;
        }
    }

    /// The model was applied; the first turn is starting.
    pub fn assistant_model_selected(
        &mut self,
        session: &crate::acp::SessionId,
        model: Option<String>,
    ) {
        if let Some(assistant) = self.assistant.as_mut()
            && assistant.session.as_ref() == Some(session)
        {
            assistant.model = model;
            assistant.state = AssistantState::Running;
        }
    }

    /// A model could not be applied and the loop already closed the session.
    pub fn assistant_model_failed(&mut self, message: impl Into<String>) {
        self.push_error(message.into());
        self.pending_assistant_request = None;
        self.assistant = None;
    }

    /// The process could not be launched.
    pub fn assistant_start_failed(&mut self, message: impl Into<String>) {
        self.pending_assistant_request = None;
        if self.assistant.is_none() {
            // The user cancelled while the launch was in flight.
            return;
        }
        self.assistant = None;
        self.push_error(message.into());
    }

    pub fn take_assistant_follow_up(&mut self) -> Option<(crate::acp::SessionId, String)> {
        self.pending_assistant_follow_up.take()
    }

    pub fn take_assistant_close(&mut self) -> Option<crate::acp::SessionId> {
        self.pending_assistant_close.take()
    }

    /// The loop closed the session; drop the modal if it was the same one.
    pub fn assistant_closed(&mut self, session: &crate::acp::SessionId) {
        if self
            .assistant
            .as_ref()
            .is_some_and(|assistant| assistant.session.as_ref() == Some(session))
        {
            self.assistant = None;
        }
    }

    pub fn assistant_follow_up_failed(&mut self, message: impl Into<String>) {
        if let Some(assistant) = self.assistant.as_mut() {
            assistant.error = Some(message.into());
            assistant.state = AssistantState::Waiting;
        }
    }

    /// Records one assistant event: streamed text, turn boundaries and the
    /// proposal parsed from the finished turn.
    pub fn record_assistant_event(&mut self, event: AssistantEvent) {
        match event {
            AssistantEvent::TurnStarted { session, turn } => {
                if let Some(assistant) = self.assistant.as_mut()
                    && assistant.session.as_ref() == Some(&session)
                {
                    assistant.state = AssistantState::Running;
                    assistant.turn = turn;
                    assistant.streaming.clear();
                    assistant.error = None;
                    assistant.proposal_error = None;
                }
            }
            AssistantEvent::Text { session, text } => {
                if let Some(assistant) = self.assistant.as_mut()
                    && assistant.session.as_ref() == Some(&session)
                {
                    assistant.streaming.push_str(&text);
                    if assistant.streaming.len() > MAX_STREAMING_BYTES {
                        let mut start = assistant.streaming.len() - MAX_STREAMING_BYTES;
                        while !assistant.streaming.is_char_boundary(start) {
                            start += 1;
                        }
                        let tail = assistant.streaming.split_off(start);
                        assistant.streaming = format!("…{tail}");
                    }
                }
            }
            AssistantEvent::TurnFinished {
                session,
                turn,
                outcome,
                transcript,
                session_closed,
                model,
                queued: _,
            } => {
                if self
                    .assistant
                    .as_ref()
                    .is_none_or(|assistant| assistant.session.as_ref() != Some(&session))
                {
                    return;
                }
                let repo = self.repo.clone();
                let Some(assistant) = self.assistant.as_mut() else {
                    return;
                };
                assistant.streaming.clear();
                assistant.turn = turn;
                if model.is_some() {
                    assistant.model = model;
                }
                if !transcript.trim().is_empty() {
                    push_message(assistant, MessageRole::Agent, transcript.clone());
                }
                match &outcome {
                    crate::tui::events::AgentRunOutcome::Failed(message) => {
                        assistant.error = Some(message.clone());
                        push_message(
                            assistant,
                            MessageRole::Notice,
                            format!("Turn failed: {message}"),
                        );
                    }
                    crate::tui::events::AgentRunOutcome::Finished(_) => {}
                }
                assistant.state = if session_closed {
                    AssistantState::Closed
                } else {
                    AssistantState::Waiting
                };
                if session_closed {
                    push_message(
                        assistant,
                        MessageRole::Notice,
                        "The agent closed the connection. You can still apply the last proposal, then close with Esc.".to_string(),
                    );
                }
                assistant.proposal = None;
                assistant.proposal_error = None;
                match core::parse_proposal(&transcript) {
                    Ok(Some(proposal)) => {
                        match core::validate(repo.as_ref(), &assistant.base, &proposal) {
                            Ok(()) => {
                                let changes = proposal.changes(&assistant.base);
                                assistant.proposal = Some(StoredProposal {
                                    summary: proposal.summary().map(str::to_string),
                                    proposal,
                                    changes,
                                });
                                assistant.scroll = 0;
                            }
                            Err(error) => {
                                assistant.proposal_error = Some(error.user_message());
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(error) => assistant.proposal_error = Some(error),
                }
            }
        }
    }

    /// Handles every key while the modal is open. `Ctrl+y` applies the current
    /// proposal, `Enter` sends the message, `Esc` closes without touching the
    /// form and `PgUp`/`PgDn` scroll the conversation.
    pub fn handle_assistant_key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> bool {
        if self.assistant.is_none() {
            return false;
        }
        let action = {
            let Some(assistant) = self.assistant.as_mut() else {
                return false;
            };
            if code == KeyCode::Char('y') && modifiers == KeyModifiers::CONTROL {
                if assistant.proposal.is_some() && assistant.session.is_some() {
                    KeyAction::Apply
                } else {
                    KeyAction::None
                }
            } else {
                match code {
                    KeyCode::Esc => KeyAction::Close,
                    KeyCode::Enter => {
                        let text = assistant.input.trim().to_string();
                        let can_send = assistant.session.is_some()
                            && matches!(
                                assistant.state,
                                AssistantState::Waiting | AssistantState::Running
                            );
                        if text.is_empty() || !can_send {
                            KeyAction::None
                        } else {
                            let session = assistant.session.clone().expect("checked above");
                            push_message(assistant, MessageRole::User, text.clone());
                            assistant.input.clear();
                            assistant.cursor = 0;
                            assistant.proposal = None;
                            assistant.proposal_error = None;
                            assistant.error = None;
                            assistant.scroll = 0;
                            KeyAction::Send(session, text)
                        }
                    }
                    KeyCode::PageUp => {
                        assistant.scroll = assistant.scroll.saturating_add(10);
                        KeyAction::None
                    }
                    KeyCode::PageDown => {
                        assistant.scroll = assistant.scroll.saturating_sub(10);
                        KeyAction::None
                    }
                    KeyCode::Backspace => {
                        backspace(assistant);
                        KeyAction::None
                    }
                    KeyCode::Delete => {
                        delete(assistant);
                        KeyAction::None
                    }
                    KeyCode::Left => {
                        assistant.cursor = assistant.cursor.saturating_sub(1);
                        KeyAction::None
                    }
                    KeyCode::Right => {
                        assistant.cursor =
                            (assistant.cursor + 1).min(assistant.input.chars().count());
                        KeyAction::None
                    }
                    KeyCode::Home => {
                        assistant.cursor = 0;
                        KeyAction::None
                    }
                    KeyCode::End => {
                        assistant.cursor = assistant.input.chars().count();
                        KeyAction::None
                    }
                    KeyCode::Char(character)
                        if !modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        insert_char(assistant, character);
                        KeyAction::None
                    }
                    _ => KeyAction::None,
                }
            }
        };
        match action {
            KeyAction::None => {}
            KeyAction::Send(session, text) => {
                self.pending_assistant_follow_up = Some((session, text));
            }
            KeyAction::Close => self.close_assistant(),
            KeyAction::Apply => self.apply_assistant_proposal(),
        }
        true
    }

    fn close_assistant(&mut self) {
        let Some(assistant) = self.assistant.as_mut() else {
            return;
        };
        if let Some(session) = assistant.session.clone() {
            self.pending_assistant_close = Some(session);
            self.assistant = None;
        } else {
            // Not launched yet: dropping the queued request is enough. If the
            // loop already took it, flag the session to close as soon as it
            // exists.
            let launched = self.pending_assistant_request.take().is_none();
            if launched {
                assistant.cancel_requested = true;
                assistant.state = AssistantState::Closed;
                assistant.messages.push(AssistantMessage {
                    role: MessageRole::Notice,
                    text: "Cancelling…".to_string(),
                });
            } else {
                self.assistant = None;
            }
        }
    }

    fn apply_assistant_proposal(&mut self) {
        let Some(assistant) = self.assistant.as_ref() else {
            return;
        };
        let Some(stored) = assistant.proposal.as_ref() else {
            return;
        };
        let proposal = stored.proposal.clone();
        let kind = assistant.base.kind();
        let session = assistant.session.clone();
        let applied = match kind {
            FormKind::Project => self.components.project_form.apply_proposal(&proposal),
            FormKind::Version => self.components.version_form.apply_proposal(&proposal),
            FormKind::Task => self.components.task_form.apply_proposal(&proposal),
        };
        if applied {
            self.push_success("Proposal applied; review the fields and save the form");
            if let Some(session) = session {
                self.pending_assistant_close = Some(session);
            }
            self.assistant = None;
        } else {
            self.push_error("the proposal does not match this form");
        }
    }
}

fn push_message(assistant: &mut FormAssistant, role: MessageRole, text: String) {
    let text = if text.len() > MAX_STREAMING_BYTES {
        let mut start = text.len() - MAX_STREAMING_BYTES;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        format!("…{}", &text[start..])
    } else {
        text
    };
    assistant.messages.push(AssistantMessage { role, text });
    if assistant.messages.len() > MAX_MESSAGES {
        assistant.messages.remove(0);
    }
    assistant.scroll = 0;
}

fn insert_char(assistant: &mut FormAssistant, character: char) {
    let byte = assistant
        .input
        .char_indices()
        .nth(assistant.cursor)
        .map_or(assistant.input.len(), |(index, _)| index);
    assistant.input.insert(byte, character);
    assistant.cursor += 1;
}

fn backspace(assistant: &mut FormAssistant) {
    if assistant.cursor == 0 {
        return;
    }
    let start = assistant
        .input
        .char_indices()
        .nth(assistant.cursor - 1)
        .map_or(0, |(index, _)| index);
    let end = assistant
        .input
        .char_indices()
        .nth(assistant.cursor)
        .map_or(assistant.input.len(), |(index, _)| index);
    assistant.input.replace_range(start..end, "");
    assistant.cursor -= 1;
}

fn delete(assistant: &mut FormAssistant) {
    let Some((start, _)) = assistant.input.char_indices().nth(assistant.cursor) else {
        return;
    };
    let end = assistant
        .input
        .char_indices()
        .nth(assistant.cursor + 1)
        .map_or(assistant.input.len(), |(index, _)| index);
    assistant.input.replace_range(start..end, "");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::stub::StubRepository;
    use crate::screens::components::keys::{ctrl, key};
    use crate::tui::events::AgentRunOutcome;

    fn app() -> App {
        App::new(std::sync::Arc::new(StubRepository::default()))
    }

    fn draft() -> FormDraft {
        FormDraft {
            kind: Some(FormKind::Project),
            name: "Alpha".to_string(),
            ..FormDraft::default()
        }
    }

    fn open(app: &mut App) {
        app.assistant = Some(FormAssistant {
            title: "New project",
            agent: "claude".to_string(),
            model: None,
            session: Some("s1".into()),
            state: AssistantState::Waiting,
            turn: 1,
            messages: Vec::new(),
            streaming: String::new(),
            proposal: None,
            error: None,
            proposal_error: None,
            input: String::new(),
            cursor: 0,
            scroll: 0,
            base: draft(),
            cancel_requested: false,
        });
    }

    #[test]
    fn a_valid_proposal_is_stored_with_its_changes() {
        let mut app = app();
        open(&mut app);
        app.record_assistant_event(AssistantEvent::TurnFinished {
            session: "s1".into(),
            turn: 1,
            outcome: AgentRunOutcome::finished("end_turn"),
            transcript: "```pmp-proposal\n{\"kind\":\"project\",\"name\":\"Beta\",\"description\":\"Better\"}\n```"
                .to_string(),
            session_closed: false,
            model: Some("opus".to_string()),
            queued: 0,
        });
        let assistant = app.assistant().unwrap();
        let stored = assistant.proposal.as_ref().unwrap();
        assert_eq!(stored.proposal.kind(), FormKind::Project);
        assert_eq!(assistant.model.as_deref(), Some("opus"));
        assert_eq!(stored.changes.len(), 2);
        assert_eq!(assistant.state, AssistantState::Waiting);
    }

    #[test]
    fn a_malformed_proposal_keeps_the_conversation_open() {
        let mut app = app();
        open(&mut app);
        app.record_assistant_event(AssistantEvent::TurnFinished {
            session: "s1".into(),
            turn: 1,
            outcome: AgentRunOutcome::finished("end_turn"),
            transcript: "```pmp-proposal\nnot json\n```".to_string(),
            session_closed: false,
            model: None,
            queued: 0,
        });
        let assistant = app.assistant().unwrap();
        assert!(assistant.proposal.is_none());
        assert!(
            assistant
                .proposal_error
                .as_deref()
                .unwrap()
                .contains("JSON")
        );
    }

    #[test]
    fn escape_requests_the_close_but_keeps_the_form_draft_behind() {
        let mut app = app();
        open(&mut app);
        assert!(app.handle_assistant_key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(app.assistant().is_none());
        assert_eq!(
            app.take_assistant_close()
                .as_ref()
                .map(crate::acp::SessionId::as_str),
            Some("s1")
        );
    }

    #[test]
    fn enter_sends_the_message_and_clears_the_box() {
        let mut app = app();
        open(&mut app);
        app.assistant.as_mut().unwrap().input = "improve it".to_string();
        assert!(app.handle_assistant_key(KeyCode::Enter, KeyModifiers::NONE));
        let assistant = app.assistant().unwrap();
        assert!(assistant.input.is_empty());
        assert_eq!(
            assistant.messages.last().unwrap().text,
            "improve it".to_string()
        );
        let (session, text) = app.take_assistant_follow_up().unwrap();
        assert_eq!(session.as_str(), "s1");
        assert_eq!(text, "improve it");
    }

    #[test]
    fn typing_and_deleting_respect_unicode_cursors() {
        let mut app = app();
        open(&mut app);
        for character in "áé".chars() {
            app.handle_assistant_key(KeyCode::Char(character), KeyModifiers::NONE);
        }
        assert_eq!(app.assistant().unwrap().cursor, 2);
        app.handle_assistant_key(KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(app.assistant().unwrap().input, "á");
        app.handle_assistant_key(KeyCode::Delete, KeyModifiers::NONE);
        assert_eq!(app.assistant().unwrap().input, "á");
    }

    #[test]
    fn apply_is_only_offered_when_a_proposal_exists() {
        let mut app = app();
        open(&mut app);
        app.handle_assistant_key(KeyCode::Char('y'), KeyModifiers::CONTROL);
        assert!(app.assistant().is_some());
    }

    #[test]
    fn a_failed_turn_is_reported_without_losing_the_proposal_flow() {
        let mut app = app();
        open(&mut app);
        app.record_assistant_event(AssistantEvent::TurnFinished {
            session: "s1".into(),
            turn: 1,
            outcome: AgentRunOutcome::failed("boom"),
            transcript: String::new(),
            session_closed: true,
            model: None,
            queued: 0,
        });
        let assistant = app.assistant().unwrap();
        assert_eq!(assistant.state, AssistantState::Closed);
        assert_eq!(assistant.error.as_deref(), Some("boom"));
    }

    #[test]
    fn ctrl_a_is_the_assist_shortcut_in_every_form() {
        let mut app = app();
        app.screen = crate::screens::Screen::ProjectForm { project_id: None };
        app.active_component().init().unwrap();
        let action = app
            .active_component()
            .handle_event(&crossterm::event::Event::Key(
                crossterm::event::KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
            ));
        assert!(matches!(
            action,
            Some(crate::screens::Action::AssistForm(_))
        ));
    }

    fn type_project_name(app: &mut App, name: &str) {
        for character in name.chars() {
            app.active_component()
                .handle_event(&crate::screens::test_utils::char_event(character));
        }
    }

    fn app_with_project_form() -> (App, tempfile::TempDir) {
        let repo = std::sync::Arc::new(StubRepository::default());
        let mut app = App::new(repo);
        let dir = tempfile::tempdir().unwrap();
        app.set_default_working_dir(Some(dir.path().to_string_lossy().into_owned()));
        app.set_agent_profiles(std::collections::BTreeMap::from([(
            "claude".to_string(),
            crate::config::AgentProfile {
                command: "true".to_string(),
                args: Vec::new(),
                env: std::collections::BTreeMap::new(),
                model: None,
            },
        )]));
        app.screen = crate::screens::Screen::ProjectForm { project_id: None };
        app.active_component().init().unwrap();
        (app, dir)
    }

    #[test]
    fn assist_form_opens_the_modal_without_touching_the_draft() {
        let (mut app, _dir) = app_with_project_form();
        type_project_name(&mut app, "Manual");
        let draft = app.components.project_form.draft();
        app.dispatch(crate::screens::Action::AssistForm(draft));
        assert!(app.assistant().is_some());
        assert!(app.take_assistant_request().is_some());
        assert_eq!(app.components.project_form.draft().name, "Manual");
    }

    #[test]
    fn rejecting_the_proposal_preserves_every_manual_edit() {
        let (mut app, _dir) = app_with_project_form();
        type_project_name(&mut app, "Manual");
        let draft = app.components.project_form.draft();
        app.queue_assistant(
            "claude".to_string(),
            draft.clone(),
            core::prepare(
                app.repo.as_ref(),
                &draft,
                Some(std::path::Path::new("/tmp")),
            )
            .unwrap(),
        );
        app.assistant.as_mut().unwrap().session = Some("s1".into());
        app.assistant.as_mut().unwrap().state = AssistantState::Waiting;
        app.handle_assistant_key(KeyCode::Esc, KeyModifiers::NONE);
        assert!(app.assistant().is_none());
        assert_eq!(app.components.project_form.draft().name, "Manual");
        assert!(app.repo.as_ref().list_projects().unwrap().is_empty());
    }

    #[test]
    fn an_accepted_proposal_fills_the_form_and_the_normal_save_creates_it() {
        let (mut app, _dir) = app_with_project_form();
        let draft = app.components.project_form.draft();
        app.queue_assistant(
            "claude".to_string(),
            draft.clone(),
            core::prepare(
                app.repo.as_ref(),
                &draft,
                Some(std::path::Path::new("/tmp")),
            )
            .unwrap(),
        );
        let proposal = Proposal::Project {
            summary: Some("clearer".to_string()),
            name: Some("Alpha".to_string()),
            description: Some("First project".to_string()),
            working_dir: None,
        };
        app.assistant.as_mut().unwrap().session = Some("s1".into());
        app.assistant.as_mut().unwrap().state = AssistantState::Waiting;
        app.assistant.as_mut().unwrap().proposal = Some(StoredProposal {
            summary: proposal.summary().map(str::to_string),
            changes: proposal.changes(&draft),
            proposal,
        });
        app.handle_assistant_key(KeyCode::Char('y'), KeyModifiers::CONTROL);
        assert!(app.assistant().is_none());
        let draft = app.components.project_form.draft();
        assert_eq!(draft.name, "Alpha");
        assert_eq!(draft.description, "First project");
        assert_eq!(
            app.take_assistant_close()
                .as_ref()
                .map(crate::acp::SessionId::as_str),
            Some("s1")
        );

        app.dispatch(crate::screens::Action::SaveProject {
            project_id: None,
            name: draft.name,
            description: draft.description,
            working_dir: draft.working_dir,
        });
        let projects = app.repo.as_ref().list_projects().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "Alpha");
    }

    #[test]
    fn key_helper_still_builds_plain_keys() {
        let _ = key(KeyCode::Enter);
        let _ = ctrl('y');
    }
}
