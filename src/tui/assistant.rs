// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Conversational ACP sessions used by the creation forms (C20).
//!
//! They are deliberately separate from [`sessions`](super::sessions): an
//! assistant has no task, no run row, no worktree, no transcript file and no
//! MCP server. Without the MCP server it cannot write PMP data; its output is
//! only text and, when ready, a validated proposal that the form copies after
//! the user accepts it.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::UnboundedSender;

use crate::acp::{
    AcpClient, ModelPicker, SessionConfigOption, SessionId, SessionUpdate,
    SessionUpdateNotification, models,
};
use crate::config::AgentProfile;
use crate::domain::agent_run::RunOutcome;
use crate::domain::error::AppError;
use crate::tui::events::{AssistantEvent, TuiEvent};

/// Largest streamed answer kept while a turn runs, in bytes.
const MAX_TRANSCRIPT_BYTES: usize = 64 * 1024;

/// The session exists and is ready for the first prompt, or waiting for the
/// user to pick a model first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedAssistant {
    pub session: SessionId,
    pub model: Option<String>,
    pub model_picker: Option<ModelPicker>,
}

struct Handle {
    agent: String,
    session: SessionId,
    client: AcpClient,
    state: Arc<StdMutex<State>>,
    options: Arc<StdMutex<Vec<SessionConfigOption>>>,
}

#[derive(Default)]
struct State {
    active: bool,
    closing: bool,
    turn: u32,
    prompt: Option<String>,
    queue: VecDeque<String>,
    model: Option<String>,
}

/// Every live form-assistant session.
pub struct AssistantSessions {
    sender: UnboundedSender<TuiEvent>,
    sessions: BTreeMap<SessionId, Handle>,
}

impl AssistantSessions {
    pub fn new(sender: UnboundedSender<TuiEvent>) -> Self {
        Self {
            sender,
            sessions: BTreeMap::new(),
        }
    }

    /// Launches `profile` in `cwd`, opens a session without the PMP MCP server
    /// and starts `prompt` unless the agent offers several models. Nothing is
    /// written to the database.
    pub async fn start(
        &mut self,
        agent: &str,
        profile: &AgentProfile,
        cwd: &Path,
        prompt: String,
    ) -> Result<StartedAssistant, AppError> {
        let client = AcpClient::launch_in(profile, cwd).await?;
        let response = match crate::tui::sessions::open_session(&client, cwd, Vec::new()).await {
            Ok(response) => response,
            Err(error) => {
                client.shutdown().await;
                return Err(error);
            }
        };
        let session = response.session_id.clone();
        let options = response.config_options;
        let requested = match models::resolve_requested(&options, profile.model.as_deref()) {
            Ok(requested) => requested,
            Err(error) => {
                client.shutdown().await;
                return Err(error);
            }
        };
        let (options, model, picker) = match requested {
            Some(value) => {
                let Some(option) = models::model_option(&options) else {
                    client.shutdown().await;
                    return Err(AppError::Validation(
                        "the agent announced no model selector".to_string(),
                    ));
                };
                match client.set_config_option(&session, &option.id, &value).await {
                    Ok(updated) => {
                        if updated.is_empty() {
                            (options, Some(value), None)
                        } else {
                            let effective =
                                models::effective_model(&updated).or_else(|| Some(value.clone()));
                            (updated, effective, None)
                        }
                    }
                    Err(error) => {
                        client.shutdown().await;
                        return Err(error);
                    }
                }
            }
            None => {
                let picker = ModelPicker::from_options(&options);
                let model = if picker.is_none() {
                    models::effective_model(&options)
                } else {
                    None
                };
                (options, model, picker)
            }
        };
        let start_now = picker.is_none();
        let state = Arc::new(StdMutex::new(State {
            prompt: Some(prompt),
            model: model.clone(),
            ..State::default()
        }));
        self.install(
            agent,
            session.clone(),
            client.clone(),
            state.clone(),
            options,
        );
        if start_now {
            start_turn(
                Context {
                    session: session.clone(),
                    agent: agent.to_string(),
                    sender: self.sender(),
                    client,
                    state,
                },
                None,
            );
        }
        Ok(StartedAssistant {
            session,
            model,
            model_picker: picker,
        })
    }

    fn sender(&self) -> UnboundedSender<TuiEvent> {
        self.sender.clone()
    }

    fn install(
        &mut self,
        agent: &str,
        session: SessionId,
        client: AcpClient,
        state: Arc<StdMutex<State>>,
        options: Vec<SessionConfigOption>,
    ) {
        self.sessions.insert(
            session.clone(),
            Handle {
                agent: agent.to_string(),
                session,
                client,
                state,
                options: Arc::new(StdMutex::new(options)),
            },
        );
    }

    pub fn contains(&self, session: &SessionId) -> bool {
        self.sessions.contains_key(session)
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// Applies the model chosen before the first prompt. `None` keeps the
    /// agent's current one.
    pub async fn apply_model(
        &self,
        session: &SessionId,
        value: Option<&str>,
    ) -> Result<Option<String>, AppError> {
        let Some(handle) = self.sessions.get(session) else {
            return Err(AppError::Validation(
                "the assistant session is no longer open".to_string(),
            ));
        };
        let (model, updated) = match value {
            Some(value) => {
                let options = lock(&handle.options).clone();
                let Some(option) = models::model_option(&options) else {
                    return Err(AppError::Validation(
                        "the agent did not announce a model selector".to_string(),
                    ));
                };
                if option.value(value).is_none() {
                    return Err(AppError::Validation(format!(
                        "model '{value}' is not available in this session"
                    )));
                }
                let updated = handle
                    .client
                    .set_config_option(session, &option.id, value)
                    .await?;
                let model = if updated.is_empty() {
                    Some(value.to_string())
                } else {
                    models::effective_model(&updated).or_else(|| Some(value.to_string()))
                };
                (model, Some(updated))
            }
            None => (models::effective_model(&lock(&handle.options)), None),
        };
        if let Some(updated) = updated
            && !updated.is_empty()
        {
            *lock(&handle.options) = updated;
        }
        lock(&handle.state).model = model.clone();
        Ok(model)
    }

    /// Starts the first turn after a model was chosen. Idempotent.
    pub fn begin_prompt(&self, session: &SessionId) -> Result<(), AppError> {
        let Some(handle) = self.sessions.get(session) else {
            return Err(AppError::Validation(
                "the assistant session is no longer open".to_string(),
            ));
        };
        let prompt = {
            let state = lock(&handle.state);
            if state.turn != 0 || state.active || state.closing {
                None
            } else {
                state.prompt.clone()
            }
        };
        if let Some(prompt) = prompt {
            start_turn(
                Context {
                    session: session.clone(),
                    agent: handle.agent.clone(),
                    sender: self.sender(),
                    client: handle.client.clone(),
                    state: handle.state.clone(),
                },
                Some(prompt),
            );
        }
        Ok(())
    }

    /// Sends a follow-up, queueing it when the agent is still answering.
    pub fn send(&self, session: &SessionId, text: impl Into<String>) -> Result<(), AppError> {
        let Some(handle) = self.sessions.get(session) else {
            return Err(AppError::Validation(
                "the assistant session is no longer open".to_string(),
            ));
        };
        let text = text.into().trim().to_string();
        if text.is_empty() {
            return Err(AppError::Validation(
                "a message cannot be empty".to_string(),
            ));
        }
        let queued = {
            let mut state = lock(&handle.state);
            if state.closing {
                return Err(AppError::Validation(
                    "the assistant session is closed".to_string(),
                ));
            }
            if state.active {
                state.queue.push_back(text.clone());
                true
            } else {
                false
            }
        };
        if !queued {
            start_turn(
                Context {
                    session: session.clone(),
                    agent: handle.agent.clone(),
                    sender: self.sender(),
                    client: handle.client.clone(),
                    state: handle.state.clone(),
                },
                Some(text),
            );
        }
        Ok(())
    }

    /// Stops the session and its process. No run or note is written.
    pub async fn close(&mut self, session: &SessionId) -> Option<SessionId> {
        let handle = self.sessions.remove(session)?;
        let active = lock(&handle.state).active;
        lock(&handle.state).closing = true;
        if active {
            let _ = handle.client.cancel(session).await;
        }
        handle.client.shutdown().await;
        Some(handle.session)
    }

    pub async fn cancel_all(&mut self) {
        let sessions: Vec<SessionId> = self.sessions.keys().cloned().collect();
        for session in sessions {
            let _ = self.close(&session).await;
        }
    }
}

/// One live turn: everything the background task needs.
struct Context {
    session: SessionId,
    agent: String,
    sender: UnboundedSender<TuiEvent>,
    client: AcpClient,
    state: Arc<StdMutex<State>>,
}

fn start_turn(ctx: Context, prompt: Option<String>) {
    let (prompt, turn) = {
        let mut state = lock(&ctx.state);
        if state.closing {
            return;
        }
        let prompt = match prompt {
            Some(prompt) => prompt,
            None => match state.prompt.take() {
                Some(prompt) => prompt,
                None => return,
            },
        };
        state.turn += 1;
        state.active = true;
        (prompt, state.turn)
    };
    let _ = ctx
        .sender
        .send(TuiEvent::Assistant(Box::new(AssistantEvent::TurnStarted {
            session: ctx.session.clone(),
            turn,
        })));
    tokio::spawn(run_turn(Arc::new(ctx), prompt, turn));
}

async fn run_turn(ctx: Arc<Context>, prompt: String, turn: u32) {
    let mut events = ctx.client.subscribe();
    let mut transcript = String::new();
    let turn_future = ctx.client.prompt(&ctx.session, prompt);
    tokio::pin!(turn_future);
    let result = loop {
        tokio::select! {
            result = &mut turn_future => break result,
            event = events.recv() => match event {
                Ok(crate::acp::AcpEvent::Update(update)) => {
                    record_update(&ctx, &update, &mut transcript);
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break turn_future.as_mut().await,
            },
        }
    };
    while let Ok(event) = events.try_recv() {
        if let crate::acp::AcpEvent::Update(update) = event {
            record_update(&ctx, &update, &mut transcript);
        }
    }
    let outcome = match result {
        Ok(stop_reason) => RunOutcome::finished(stop_reason.as_str()),
        Err(error) => RunOutcome::failed(error.user_message()),
    };
    let session_closed = matches!(outcome, RunOutcome::Failed(_)) || ctx.client.is_closed();
    let (queued, model) = {
        let mut state = lock(&ctx.state);
        state.active = false;
        if session_closed {
            state.closing = true;
        }
        (state.queue.len(), state.model.clone())
    };
    let _ = ctx.sender.send(TuiEvent::Assistant(Box::new(
        AssistantEvent::TurnFinished {
            session: ctx.session.clone(),
            turn,
            outcome,
            transcript,
            session_closed,
            model,
            queued,
        },
    )));
    if !session_closed {
        let next = lock(&ctx.state).queue.pop_front();
        if let Some(next) = next {
            start_turn(
                Context {
                    session: ctx.session.clone(),
                    agent: ctx.agent.clone(),
                    sender: ctx.sender.clone(),
                    client: ctx.client.clone(),
                    state: ctx.state.clone(),
                },
                Some(next),
            );
        }
    }
}

fn record_update(ctx: &Context, notification: &SessionUpdateNotification, transcript: &mut String) {
    match &notification.update {
        SessionUpdate::AgentMessageChunk { content, .. } => {
            let Some(text) = content.as_text() else {
                return;
            };
            transcript.push_str(text);
            if transcript.len() > MAX_TRANSCRIPT_BYTES {
                let mut start = transcript.len() - MAX_TRANSCRIPT_BYTES;
                while !transcript.is_char_boundary(start) {
                    start += 1;
                }
                let tail = transcript.split_off(start);
                *transcript = format!("…{tail}");
            }
            let _ = ctx
                .sender
                .send(TuiEvent::Assistant(Box::new(AssistantEvent::Text {
                    session: ctx.session.clone(),
                    text: text.to_string(),
                })));
        }
        SessionUpdate::ConfigOptionUpdate { config_options } => {
            let model = models::effective_model(config_options);
            lock(&ctx.state).model = model;
        }
        _ => {}
    }
}

fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::sim::{self, SimOptions};
    use crate::tui::events::{AssistantEvent, TuiEvent};
    use serde_json::json;
    use tokio::sync::mpsc::unbounded_channel;

    async fn session(
        updates: Vec<serde_json::Value>,
        prompt: &str,
    ) -> (
        AssistantSessions,
        tokio::sync::mpsc::UnboundedReceiver<TuiEvent>,
        SessionId,
    ) {
        let (client, _agent) = sim::spawn(SimOptions {
            session_id: "assistant-1".to_string(),
            updates,
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let response = client.new_session_response(workspace.path()).await.unwrap();
        let session = response.session_id;
        let (sender, receiver) = unbounded_channel();
        let mut sessions = AssistantSessions::new(sender);
        let state = Arc::new(StdMutex::new(State {
            prompt: Some(prompt.to_string()),
            ..State::default()
        }));
        sessions.install("claude", session.clone(), client, state, Vec::new());
        (sessions, receiver, session)
    }

    #[tokio::test]
    async fn a_turn_streams_text_and_finishes_with_the_transcript() {
        let (mut sessions, mut receiver, session) = session(
            vec![json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "Here is a proposal." }
            })],
            "help me",
        )
        .await;
        sessions.begin_prompt(&session).unwrap();
        let started = receiver.recv().await.unwrap();
        assert!(matches!(
            started,
            TuiEvent::Assistant(event) if matches!(*event, AssistantEvent::TurnStarted { turn: 1, .. })
        ));
        let text = receiver.recv().await.unwrap();
        assert!(matches!(
            text,
            TuiEvent::Assistant(event) if matches!(*event, AssistantEvent::Text { .. })
        ));
        let finished = receiver.recv().await.unwrap();
        match finished {
            TuiEvent::Assistant(event) => match *event {
                AssistantEvent::TurnFinished {
                    transcript,
                    session_closed,
                    turn,
                    ..
                } => {
                    assert_eq!(turn, 1);
                    assert!(transcript.contains("Here is a proposal."));
                    assert!(!session_closed);
                }
                other => panic!("unexpected event: {other:?}"),
            },
            other => panic!("unexpected event: {other:?}"),
        }
        let _ = sessions.close(&session).await;
    }

    #[tokio::test]
    async fn a_model_can_be_applied_before_the_first_prompt() {
        let (client, agent) = sim::spawn(SimOptions {
            session_id: "assistant-2".to_string(),
            config_options: vec![json!({
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "sonnet",
                "options": [
                    { "value": "sonnet", "name": "Sonnet" },
                    { "value": "opus", "name": "Opus" }
                ]
            })],
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let response = client.new_session_response(workspace.path()).await.unwrap();
        let session = response.session_id;
        let (sender, _receiver) = unbounded_channel();
        let mut sessions = AssistantSessions::new(sender);
        let state = Arc::new(StdMutex::new(State {
            prompt: Some("hello".to_string()),
            ..State::default()
        }));
        sessions.install(
            "claude",
            session.clone(),
            client,
            state,
            response.config_options,
        );
        let model = sessions.apply_model(&session, Some("opus")).await.unwrap();
        assert_eq!(model.as_deref(), Some("opus"));
        assert_eq!(agent.set_config_params().len(), 1);
        assert_eq!(agent.set_config_params()[0]["value"], "opus");
        let _ = sessions.close(&session).await;
    }

    #[tokio::test]
    async fn closing_an_assistant_does_not_publish_a_run_style_event() {
        let (mut sessions, mut receiver, session) = session(Vec::new(), "hello").await;
        let closed = sessions.close(&session).await;
        assert_eq!(closed.as_ref().map(SessionId::as_str), Some("assistant-1"));
        assert!(receiver.try_recv().is_err());
        assert!(!sessions.contains(&session));
    }
}
