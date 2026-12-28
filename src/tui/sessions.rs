// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The agent sessions the TUI is streaming.
//!
//! A session is created by the flow that sends a PMP task to an agent (C3).
//! Since C18 it survives the end of a turn: the process, the ACP session and
//! its context stay available so the user can send follow-ups from the panel.
//! Only one run of the task is persisted; it stays `running` until the session
//! is explicitly closed, the connection fails or the interface exits, and its
//! closing note is written once.
//!
//! This registry owns the plumbing around a session: the bridge task that
//! forwards the client's events into the single TUI channel, the turn loop,
//! the follow-up queue and the orderly shutdown that never leaves an agent
//! process running.
//!
//! Progress is forwarded as [`TuiEvent::Agent`], tagged with the session and
//! the profile, so the loop can route it without knowing which agent produced
//! it. Updates are disposable under back-pressure: a slow consumer loses the
//! oldest ones instead of stalling the agent.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, MutexGuard, PoisonError};

use serde_json::json;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;

use crate::acp::{
    AcpClient, AcpEvent, Decision, LoadSessionRequest, McpServer, ModelPicker, NewSessionRequest,
    PermissionHandler, PermissionRequest, SessionConfigOption, SessionId, SessionUpdate,
    SessionUpdateNotification, models, pmp_mcp_server,
};
use crate::application::runs::{self, PreparedResume, PreparedRun};
use crate::config::AgentProfile;
use crate::db::repository::Repository;
use crate::domain::agent_run::{AgentRunStatus, RunOutcome, RunWorkspace};
use crate::domain::error::AppError;
use crate::tui::events::{
    AgentEvent, AgentSessionClosed, AgentTurnFinished, AgentTurnStarted, PermissionAsk,
    PermissionReply, TuiEvent,
};
use crate::tui::transcript::{self, Actor, EntryType};

/// Largest agent message text kept for the closing note, in bytes. A long
/// session keeps its last output instead of growing without bound.
const MAX_TRANSCRIPT_BYTES: usize = 16 * 1024;

/// What happened to a follow-up the user sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUp {
    /// The agent is working; the text waits for the current turn to end.
    Queued,
    /// The text started a new turn immediately.
    Sent,
}

/// A run that was launched: its session, its persisted id and the isolated
/// worktree the agent works in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedRun {
    pub session: SessionId,
    pub run_id: i64,
    pub workspace: RunWorkspace,
    /// Effective model already applied (profile default or CLI override), or
    /// the agent's current one when it had nothing to choose.
    pub model: Option<String>,
    /// Set when the agent announced models and the caller must ask the user
    /// before the prompt. The first turn has **not** started yet.
    pub model_picker: Option<ModelPicker>,
}

/// A closed run whose session was reopened over its retained worktree. The
/// replay is returned for the live conversation and never rewritten into the
/// historical JSONL transcript.
#[derive(Debug, Clone)]
pub struct ResumedRun {
    pub session: SessionId,
    pub run_id: i64,
    pub task_id: i64,
    /// Effective model after restoring/applying the saved one.
    pub model: Option<String>,
    /// Non-fatal notice, e.g. when the saved model is no longer available.
    pub warning: Option<String>,
    /// `session/update` notifications replayed by `session/load`, in order.
    pub replay: Vec<SessionUpdateNotification>,
}

/// One streaming session: the client, the profile it came from and the task
/// that forwards its updates.
struct Session {
    agent: String,
    client: AcpClient,
    bridge: JoinHandle<()>,
    /// `None` for a session registered without a persisted run, which tests
    /// use to exercise the bridge in isolation.
    ctx: Option<Arc<SessionContext>>,
}

/// Everything a turn task needs. Shared by every turn of the session.
struct SessionContext {
    agent: String,
    session: SessionId,
    task_id: i64,
    project_id: i64,
    run_id: i64,
    sender: UnboundedSender<TuiEvent>,
    repo: Arc<dyn Repository>,
    client: AcpClient,
    /// JSONL file of the session, when transcripts are enabled.
    transcript_path: Option<PathBuf>,
    /// Profile `env` values that must never reach the transcript.
    secrets: Vec<String>,
    /// The implementation prompt, kept until the first turn starts (after a
    /// model is chosen, when the agent announces models).
    prompt: String,
    state: StdMutex<TurnState>,
}

/// Mutable conversation state, guarded by a short-lived lock.
#[derive(Default)]
struct TurnState {
    /// 1-based turn counter. Zero before the first prompt.
    turn: u32,
    /// Whether a prompt turn is in flight.
    active: bool,
    /// The session is closing: no new turn may start.
    closing: bool,
    /// The run row was already finished. Closing twice is harmless.
    finished: bool,
    /// Follow-ups written while the agent was working, oldest first.
    queue: VecDeque<String>,
    /// Agent message text of the whole session, capped.
    agent_text: String,
    /// The last turn's outcome, used to close the run.
    last_outcome: Option<RunOutcome>,
    /// `Ctrl+x` was pressed for the current or the last turn.
    cancel_requested: bool,
    /// Configuration options announced by the agent, updated after each
    /// `session/set_config_option` (C21).
    config_options: Vec<SessionConfigOption>,
    /// Effective model of the session, once applied.
    model: Option<String>,
    /// This session was reopened over a terminal row; the row only goes back
    /// to `running`/`active` when the first follow-up is actually sent.
    needs_reopen: bool,
}

impl TurnState {
    fn push_agent_text(&mut self, text: &str) {
        self.agent_text.push_str(text);
        if self.agent_text.len() > MAX_TRANSCRIPT_BYTES {
            let mut start = self.agent_text.len() - MAX_TRANSCRIPT_BYTES;
            while !self.agent_text.is_char_boundary(start) {
                start += 1;
            }
            let tail = self.agent_text.split_off(start);
            self.agent_text = format!("…{tail}");
        }
    }
}

/// Every live agent session, keyed by session id.
///
/// Dropping the registry without [`AgentSessions::cancel_all`] is the safety
/// net, not the plan: each client kills its child when dropped, so nothing is
/// orphaned even if the TUI is torn down abruptly. The loop always closes
/// first, which writes the closing note, closes stdin and gives the agent a
/// chance to exit on its own.
pub struct AgentSessions {
    sender: UnboundedSender<TuiEvent>,
    sessions: BTreeMap<SessionId, Session>,
    /// Directory for the JSONL transcript of each run. `None` disables
    /// transcripts, which is what unit tests that do not exercise them use.
    runs_dir: Option<PathBuf>,
    /// Executable injected as the PMP MCP server. Tests override it with the
    /// compiled binary; production uses the running executable.
    mcp_executable: Option<PathBuf>,
    /// PMP data directory, used to point the injected server at the same DB.
    mcp_data_dir: Option<PathBuf>,
    /// Root of the per-run worktrees, outside every project checkout.
    worktrees_dir: Option<PathBuf>,
    /// Form-assistant sessions: no task, no run and no MCP server (C20).
    assistants: crate::tui::assistant::AssistantSessions,
    /// Test seam: replaces the launched process with an in-memory client.
    #[cfg(test)]
    test_client: Option<AcpClient>,
}

impl AgentSessions {
    /// A registry that publishes into the TUI channel behind `sender`.
    pub fn new(sender: UnboundedSender<TuiEvent>) -> Self {
        Self {
            sender: sender.clone(),
            sessions: BTreeMap::new(),
            runs_dir: None,
            mcp_executable: None,
            mcp_data_dir: None,
            worktrees_dir: None,
            assistants: crate::tui::assistant::AssistantSessions::new(sender),
            #[cfg(test)]
            test_client: None,
        }
    }

    /// Injects an already-connected client for resume tests instead of
    /// spawning the profile's process.
    #[cfg(test)]
    pub(crate) fn with_test_client(mut self, client: AcpClient) -> Self {
        self.test_client = Some(client);
        self
    }

    /// Creates the isolated worktree of every run under `dir`.
    pub fn with_worktrees_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.worktrees_dir = Some(dir.into());
        self
    }

    /// Writes each run's conversation to `<dir>/<run id>.jsonl`.
    pub fn with_runs_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.runs_dir = Some(dir.into());
        self
    }

    /// Overrides the executable spawned as the PMP MCP server. Production
    /// leaves it unset so [`std::env::current_exe`] is used.
    pub fn with_mcp_executable(mut self, executable: impl Into<PathBuf>) -> Self {
        self.mcp_executable = Some(executable.into());
        self
    }

    /// Points the injected MCP server at the data directory of this PMP.
    pub fn with_mcp_data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.mcp_data_dir = Some(dir.into());
        self
    }

    fn mcp_executable(&self) -> Result<PathBuf, AppError> {
        if let Some(executable) = &self.mcp_executable {
            return Ok(executable.clone());
        }
        std::env::current_exe().map_err(|error| {
            AppError::AgentUnavailable(format!(
                "cannot resolve the pmp executable for the MCP server: {error}"
            ))
        })
    }

    /// Starts streaming `client`'s events as `session`, without a persisted
    /// run. Registering the same session twice replaces the previous entry: its
    /// bridge stops and its client is dropped, which kills a leaked child.
    pub fn register(&mut self, agent: impl Into<String>, session: SessionId, client: AcpClient) {
        let agent = agent.into();
        let bridge = bridge(&agent, &session, client.clone(), &self.sender);
        self.sessions.insert(
            session,
            Session {
                agent,
                client,
                bridge,
                ctx: None,
            },
        );
    }

    /// Whether `session` is being streamed.
    pub fn contains(&self, session: &SessionId) -> bool {
        self.sessions.contains_key(session)
    }

    /// Stops streaming `session` and hands its client back, without finishing
    /// anything. Kept for the bridge tests; production closes with
    /// [`AgentSessions::close`].
    pub fn remove(&mut self, session: &SessionId) -> Option<AcpClient> {
        let session = self.sessions.remove(session)?;
        session.bridge.abort();
        Some(session.client)
    }

    /// Names and ids of the live sessions, for the status line C7 adds.
    pub fn running(&self) -> impl Iterator<Item = (&str, &SessionId)> {
        self.sessions
            .iter()
            .map(|(session, handle)| (handle.agent.as_str(), session))
    }

    /// Launches `profile` in an isolated worktree of the prepared checkout,
    /// creates the session, marks the task `in_progress` and starts the first
    /// turn in the background.
    ///
    /// The run is begun first, because its worktree is named after its id. Any
    /// later failure closes that run with the reason and releases the worktree
    /// when nothing was done in it, so a failed launch leaves no resources
    /// behind and never leaves the task in progress with nobody working on it.
    pub async fn start_task(
        &mut self,
        agent: &str,
        profile: &AgentProfile,
        prepared: &PreparedRun,
        repo: Arc<dyn Repository>,
    ) -> Result<StartedRun, AppError> {
        let run = runs::begin(
            repo.as_ref(),
            prepared.task_id,
            agent,
            runs::UNSTARTED_SESSION,
        )?;
        let run_id = run.id.ok_or(AppError::Internal)?;
        let Some(worktrees_dir) = self.worktrees_dir.clone() else {
            return Err(fail_launch(
                repo.as_ref(),
                run_id,
                agent,
                AppError::Internal,
            ));
        };
        let workspace = runs::provision(repo.as_ref(), run_id, prepared, &worktrees_dir)
            .map_err(|error| fail_launch(repo.as_ref(), run_id, agent, error))?;
        let mcp_executable = self
            .mcp_executable()
            .map_err(|error| fail_launch(repo.as_ref(), run_id, agent, error))?;
        let client = AcpClient::launch_in(profile, &workspace.path)
            .await
            .map_err(|error| fail_launch(repo.as_ref(), run_id, agent, error))?;
        let mcp_server = pmp_mcp_server(
            &mcp_executable,
            prepared.project_id,
            run_id,
            prepared.task_id,
            self.mcp_data_dir.as_deref(),
        );
        let response = match open_session(&client, &workspace.path, vec![mcp_server]).await {
            Ok(response) => response,
            Err(error) => {
                client.shutdown().await;
                return Err(fail_launch(repo.as_ref(), run_id, agent, error));
            }
        };
        let session = response.session_id.clone();
        if let Err(error) = runs::attach_session(repo.as_ref(), run_id, session.as_str()) {
            client.shutdown().await;
            return Err(fail_launch(repo.as_ref(), run_id, agent, error));
        }
        let initial = match models::resolve_initial(
            &client,
            &session,
            response.config_options,
            profile.model.as_deref(),
        )
        .await
        {
            Ok(initial) => initial,
            Err(error) => {
                client.shutdown().await;
                return Err(fail_launch(repo.as_ref(), run_id, agent, error));
            }
        };
        let options = initial.config_options;
        let model = initial.model;
        let picker = initial.model_picker;
        if let Err(error) = runs::attach_model(repo.as_ref(), run_id, model.as_deref()) {
            client.shutdown().await;
            return Err(fail_launch(repo.as_ref(), run_id, agent, error));
        }
        let start_now = picker.is_none();
        self.open_run(
            client,
            session.clone(),
            agent,
            prepared,
            run_id,
            repo,
            profile,
            options,
            model.clone(),
            start_now,
        )
        .await?;
        Ok(StartedRun {
            session,
            run_id,
            workspace: workspace.record(),
            model,
            model_picker: picker,
        })
    }

    /// Reopens a closed run over its retained worktree: launches the saved
    /// profile in the worktree, initializes ACP, checks `loadSession`, captures
    /// the `session/load` replay losslessly, reconnects the original PMP MCP
    /// server and restores the conversation and model. The session is left
    /// waiting for a reply without sending a prompt; the run row stays terminal
    /// until the first follow-up. Any failure shuts the agent down and leaves
    /// the row, worktree and transcript untouched.
    pub async fn resume_task(
        &mut self,
        prepared: &PreparedResume,
        repo: Arc<dyn Repository>,
    ) -> Result<ResumedRun, AppError> {
        let mcp_executable = self.mcp_executable()?;
        let client = self
            .launch_resume_client(&prepared.profile, &prepared.workspace)
            .await?;
        let secrets: Vec<String> = prepared.profile.env.values().cloned().collect();
        let transcript_path = prepared.transcript_path.clone().or_else(|| {
            self.runs_dir
                .as_deref()
                .map(|dir| dir.join(format!("{}.jsonl", prepared.run_id)))
        });
        let mcp_server = pmp_mcp_server(
            &mcp_executable,
            prepared.project_id,
            prepared.run_id,
            prepared.task_id,
            self.mcp_data_dir.as_deref(),
        );
        let sender = self.sender.clone();
        let session = SessionId::new(prepared.session_id.clone());

        let outcome = async {
            let initialization = client.initialize().await?;
            if !initialization.agent_capabilities.load_session {
                return Err(AppError::AgentFailed(
                    "the agent does not support loading sessions: it did not advertise \
                     agentCapabilities.loadSession; start a new session instead"
                        .to_string(),
                ));
            }
            let request = LoadSessionRequest {
                session_id: session.clone(),
                cwd: prepared.workspace.to_string_lossy().into_owned(),
                mcp_servers: vec![mcp_server],
            };
            let (response, replay) = client.load_session_replay_with(request).await?;

            let mut config_options = response.config_options;
            let restored = models::effective_model(&config_options);
            let mut warning = None;
            let model = match prepared
                .model
                .as_deref()
                .map(str::trim)
                .filter(|model| !model.is_empty())
            {
                Some(saved) if models::is_announced(&config_options, saved) => {
                    let applied = models::apply_selection(
                        &client,
                        &session,
                        config_options,
                        Some(saved),
                    )
                    .await?;
                    config_options = applied.config_options;
                    applied.model
                }
                Some(saved) => {
                    let restored_label = restored
                        .clone()
                        .unwrap_or_else(|| "agent default".to_string());
                    warning = Some(format!(
                        "saved model '{saved}' is no longer available; keeping the restored model ({restored_label})"
                    ));
                    restored
                }
                None => restored,
            };

            let ctx = Arc::new(SessionContext {
                agent: prepared.agent.clone(),
                session: session.clone(),
                task_id: prepared.task_id,
                project_id: prepared.project_id,
                run_id: prepared.run_id,
                sender,
                repo,
                client: client.clone(),
                transcript_path: transcript_path.clone(),
                secrets: secrets.clone(),
                prompt: String::new(),
                state: StdMutex::new(TurnState {
                    config_options,
                    model: model.clone(),
                    needs_reopen: true,
                    ..TurnState::default()
                }),
            });
            // The marker is written only after every fallible step succeeded,
            // so a failed reopen leaves the transcript untouched. The replay
            // itself stays in the live conversation, never in the JSONL.
            if let Some(path) = &transcript_path {
                match transcript::Writer::open(path, prepared.run_id, secrets.clone()) {
                    Ok(mut writer) => writer.append(
                        0,
                        Actor::System,
                        EntryType::SessionResume,
                        json!({
                            "agent": prepared.agent,
                            "session": session.as_str(),
                        }),
                    ),
                    Err(error) => tracing::warn!(
                        %error,
                        path = %path.display(),
                        "cannot record the session resume marker"
                    ),
                }
            }
            Ok::<_, AppError>((ctx, replay, model, warning))
        }
        .await;

        match outcome {
            Ok((ctx, replay, model, warning)) => {
                client.on_permission_request(permission_handler(ctx.clone()));
                self.install(ctx, client);
                Ok(ResumedRun {
                    session,
                    run_id: prepared.run_id,
                    task_id: prepared.task_id,
                    model,
                    warning,
                    replay,
                })
            }
            Err(error) => {
                client.shutdown().await;
                Err(error)
            }
        }
    }

    async fn launch_resume_client(
        &mut self,
        profile: &AgentProfile,
        workspace: &Path,
    ) -> Result<AcpClient, AppError> {
        #[cfg(test)]
        if let Some(client) = self.test_client.take() {
            return Ok(client);
        }
        AcpClient::launch_in(profile, workspace).await
    }

    /// Whether `session` was reopened and still waits for its first follow-up
    /// to move the persisted row back to `running`.
    pub(crate) fn awaiting_reopen(&self, session: &SessionId) -> bool {
        self.sessions
            .get(session)
            .and_then(|handle| handle.ctx.as_ref())
            .is_some_and(|ctx| {
                let state = lock(&ctx.state);
                state.needs_reopen && !state.closing && !state.finished
            })
    }

    /// Applies the model chosen for a session that was waiting for it and
    /// records the effective model in run history. `None` keeps the agent's
    /// current default. It never sends the prompt; call [`Self::begin_prompt`]
    /// afterwards.
    pub async fn apply_model(
        &self,
        session: &SessionId,
        value: Option<&str>,
    ) -> Result<Option<String>, AppError> {
        let Some(handle) = self.sessions.get(session) else {
            return Err(AppError::Validation(
                "the agent session is no longer open".to_string(),
            ));
        };
        let Some(ctx) = &handle.ctx else {
            return Err(AppError::Validation(
                "the agent session is no longer open".to_string(),
            ));
        };
        let options = lock(&ctx.state).config_options.clone();
        let applied = models::apply_selection(&ctx.client, session, options, value).await?;
        {
            let mut state = lock(&ctx.state);
            state.config_options = applied.config_options;
            state.model = applied.model.clone();
        }
        runs::attach_model(ctx.repo.as_ref(), ctx.run_id, applied.model.as_deref())?;
        Ok(applied.model)
    }

    /// Starts the first turn after a model was chosen. Idempotent: a session
    /// whose first turn already started is left alone.
    pub fn begin_prompt(&self, session: &SessionId) -> Result<(), AppError> {
        let Some(handle) = self.sessions.get(session) else {
            return Err(AppError::Validation(
                "the agent session is no longer open".to_string(),
            ));
        };
        let Some(ctx) = &handle.ctx else {
            return Err(AppError::Validation(
                "the agent session is no longer open".to_string(),
            ));
        };
        let start = {
            let state = lock(&ctx.state);
            state.turn == 0 && !state.active && !state.closing && !state.finished
        };
        if start {
            start_turn(ctx.clone(), ctx.prompt.clone(), Actor::Pmp);
        }
        Ok(())
    }

    /// Starts the first turn of an already-open session of `run_id`.
    #[allow(clippy::too_many_arguments)]
    async fn open_run(
        &mut self,
        client: AcpClient,
        session: SessionId,
        agent: &str,
        prepared: &PreparedRun,
        run_id: i64,
        repo: Arc<dyn Repository>,
        profile: &AgentProfile,
        config_options: Vec<SessionConfigOption>,
        model: Option<String>,
        start_now: bool,
    ) -> Result<(), AppError> {
        let secrets: Vec<String> = profile.env.values().cloned().collect();
        let transcript_path = self
            .runs_dir
            .as_deref()
            .map(|dir| dir.join(format!("{run_id}.jsonl")));
        if let Some(path) = &transcript_path {
            match transcript::Writer::open(path, run_id, secrets.clone()) {
                Ok(mut writer) => {
                    writer.append(
                        0,
                        Actor::System,
                        EntryType::SessionOpen,
                        json!({ "agent": agent, "session": session.as_str() }),
                    );
                    if let Err(error) =
                        runs::attach_transcript(repo.as_ref(), run_id, &path.to_string_lossy())
                    {
                        tracing::warn!(
                            %error,
                            path = %path.display(),
                            "cannot link the agent run transcript"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        path = %path.display(),
                        "cannot create the agent run transcript"
                    );
                }
            }
        }
        if let Err(error) = runs::mark_started(repo.as_ref(), prepared.task_id) {
            client.shutdown().await;
            return Err(fail_launch(repo.as_ref(), run_id, agent, error));
        }
        let ctx = Arc::new(SessionContext {
            agent: agent.to_string(),
            session: session.clone(),
            task_id: prepared.task_id,
            project_id: prepared.project_id,
            run_id,
            sender: self.sender.clone(),
            repo: repo.clone(),
            client: client.clone(),
            transcript_path,
            secrets,
            prompt: prepared.prompt.clone(),
            state: StdMutex::new(TurnState {
                config_options,
                model,
                ..TurnState::default()
            }),
        });
        client.on_permission_request(permission_handler(ctx.clone()));
        self.install(ctx.clone(), client);
        if start_now {
            start_turn(ctx, prepared.prompt.clone(), Actor::Pmp);
        }
        Ok(())
    }

    /// Starts the prompt turn on an already-open client and registers the
    /// session, so tests and the simulated agent share one path. It persists
    /// the run exactly like [`AgentSessions::start_task`].
    pub fn start_prompt(
        &mut self,
        client: AcpClient,
        session: SessionId,
        agent: &str,
        task_id: i64,
        prompt: String,
        repo: Arc<dyn Repository>,
    ) -> Result<(), AppError> {
        let task = repo.get_task(task_id)?;
        let run = runs::begin(repo.as_ref(), task_id, agent, session.as_str())?;
        let run_id = run.id.ok_or(AppError::Internal)?;
        let secrets = Vec::new();
        let transcript_path = self
            .runs_dir
            .as_deref()
            .map(|dir| dir.join(format!("{run_id}.jsonl")));
        if let Some(path) = &transcript_path {
            match transcript::Writer::open(path, run_id, secrets.clone()) {
                Ok(mut writer) => writer.append(
                    0,
                    Actor::System,
                    EntryType::SessionOpen,
                    json!({ "agent": agent, "session": session.as_str() }),
                ),
                Err(error) => {
                    tracing::warn!(%error, path = %path.display(), "cannot create the transcript")
                }
            }
            let _ = runs::attach_transcript(repo.as_ref(), run_id, &path.to_string_lossy());
        }
        runs::mark_started(repo.as_ref(), task_id)?;
        let ctx = Arc::new(SessionContext {
            agent: agent.to_string(),
            session: session.clone(),
            task_id,
            project_id: task.project_id,
            run_id,
            sender: self.sender.clone(),
            repo,
            client: client.clone(),
            transcript_path,
            secrets,
            prompt: prompt.clone(),
            state: StdMutex::new(TurnState::default()),
        });
        client.on_permission_request(permission_handler(ctx.clone()));
        self.install(ctx.clone(), client);
        start_turn(ctx, prompt, Actor::Pmp);
        Ok(())
    }

    fn install(&mut self, ctx: Arc<SessionContext>, client: AcpClient) {
        let agent = ctx.agent.clone();
        let session = ctx.session.clone();
        let bridge = bridge(&agent, &session, client.clone(), &self.sender);
        self.sessions.insert(
            session,
            Session {
                agent,
                client,
                bridge,
                ctx: Some(ctx),
            },
        );
    }

    /// Sends a follow-up to a live session: started now when the agent is
    /// idle, queued until the current turn ends otherwise.
    pub fn send_follow_up(
        &self,
        session: &SessionId,
        text: impl Into<String>,
    ) -> Result<FollowUp, AppError> {
        let Some(handle) = self.sessions.get(session) else {
            return Err(AppError::Validation(
                "the agent session is no longer open".to_string(),
            ));
        };
        let Some(ctx) = &handle.ctx else {
            return Err(AppError::Validation(
                "the agent session is no longer open".to_string(),
            ));
        };
        let text = text.into().trim().to_string();
        if text.is_empty() {
            return Err(AppError::Validation(
                "a follow-up cannot be empty".to_string(),
            ));
        }
        let active = {
            let mut state = lock(&ctx.state);
            if state.closing || state.finished {
                return Err(AppError::Validation(
                    "the agent session is closed".to_string(),
                ));
            }
            if state.active {
                state.queue.push_back(text.clone());
                return Ok(FollowUp::Queued);
            }
            if state.needs_reopen {
                // Validating the task, moving it to `in_progress` and activating
                // the terminal/retained row happen atomically. On any refusal
                // the session stays open, idle and awaiting its first follow-up.
                runs::reopen(ctx.repo.as_ref(), ctx.run_id)?;
                state.needs_reopen = false;
            } else {
                // The live row is already running, but an external writer may
                // have marked the task done since the previous turn. Refuse
                // before reserving the turn or writing anything.
                runs::mark_started(ctx.repo.as_ref(), ctx.task_id)?;
            }
            state.active = true;
            state.turn += 1;
            state.cancel_requested = false;
            state.turn
        };
        // `active` is the new turn number here; the state lock reserved and
        // validated the turn, so already-reserved turn goes straight to spawn.
        start_reserved_turn(ctx.clone(), text, Actor::User, active);
        Ok(FollowUp::Sent)
    }

    /// Asks one session to stop its current turn. The session stays alive: the
    /// user can still send a follow-up afterwards.
    pub async fn cancel(&self, session: &SessionId) -> Result<(), AppError> {
        let Some(handle) = self.sessions.get(session) else {
            return Ok(());
        };
        if let Some(ctx) = &handle.ctx {
            lock(&ctx.state).cancel_requested = true;
        }
        handle.client.cancel(session).await
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// Closes one session: stops its turn, shuts the process down and finishes
    /// its single run row with a closing note built from the agent's text.
    ///
    /// It is safe to call more than once for the same session: the second call
    /// finds nothing and returns `None`. `runs::finish` is idempotent too, so a
    /// race with a failing turn never duplicates the note.
    pub async fn close(&mut self, session: &SessionId) -> Option<AgentSessionClosed> {
        let handle = self.sessions.remove(session)?;
        handle.bridge.abort();
        let Some(ctx) = handle.ctx else {
            let _ = handle.client.cancel(session).await;
            handle.client.shutdown().await;
            return None;
        };
        let (status, stop_reason, summary, note, turns, was_active, untouched_reopen) = {
            let mut state = lock(&ctx.state);
            state.closing = true;
            state.queue.clear();
            let was_active = state.active;
            let cancel = state.cancel_requested || was_active;
            let outcome = close_outcome(state.last_outcome.as_ref());
            let (status, stop_reason) = runs::closing_status(&outcome, cancel);
            let stop_reason = if status == AgentRunStatus::Cancelled {
                Some("cancelled".to_string())
            } else {
                stop_reason
            };
            let mut summary = runs::closing_summary(&ctx.agent, &outcome, cancel);
            let turns = state.turn;
            if turns > 1 {
                summary = format!("{summary} Turns: {turns}.");
            }
            let note = runs::closing_note(
                &ctx.agent,
                &outcome,
                &state.agent_text,
                cancel,
                ctx.run_id,
                ctx.transcript_path
                    .as_deref()
                    .and_then(|path| path.to_str()),
            );
            // A reopened session closed before sending any follow-up must not
            // touch its terminal row, worktree or note.
            let untouched_reopen = state.needs_reopen && turns == 0;
            state.finished = true;
            (
                status,
                stop_reason,
                summary,
                note,
                turns,
                was_active,
                untouched_reopen,
            )
        };
        if was_active || turns > 0 {
            let _ = handle.client.cancel(&ctx.session).await;
        }
        handle.client.shutdown().await;
        if untouched_reopen {
            let existing = ctx.repo.get_agent_run(ctx.run_id).ok();
            let status = existing.as_ref().map_or(status, |run| run.status);
            let summary = existing
                .and_then(|run| run.summary)
                .unwrap_or_else(|| format!("Agent {} closed without new turns.", ctx.agent));
            return Some(AgentSessionClosed {
                session: ctx.session.clone(),
                task_id: ctx.task_id,
                status,
                summary,
                turns: 0,
                finish_error: None,
            });
        }
        if let Some(path) = &ctx.transcript_path
            && let Ok(mut writer) = transcript::Writer::open(path, ctx.run_id, ctx.secrets.clone())
        {
            writer.append(
                turns.max(1),
                Actor::System,
                EntryType::SessionClose,
                json!({
                    "status": status.as_str(),
                    "stop_reason": stop_reason,
                    "summary": summary,
                    "turns": turns,
                }),
            );
        }
        let finish_error = match runs::finish(
            ctx.repo.as_ref(),
            ctx.run_id,
            status,
            stop_reason.as_deref(),
            &summary,
            &note,
        ) {
            Ok(_) => None,
            Err(error) => {
                tracing::warn!(%error, run = ctx.run_id, "cannot finish the agent run");
                Some(error.user_message())
            }
        };
        Some(AgentSessionClosed {
            session: ctx.session.clone(),
            task_id: ctx.task_id,
            status,
            summary,
            turns,
            finish_error,
        })
    }

    /// Closes every session, writing each closing note once and shutting each
    /// agent down. Called once when the TUI or the CLI exits, whatever the
    /// reason.
    pub async fn cancel_all(&mut self) {
        let sessions: Vec<SessionId> = self.sessions.keys().cloned().collect();
        for session in sessions {
            let _ = self.close(&session).await;
        }
        self.assistants.cancel_all().await;
    }

    /// Launches a form assistant. It never touches the database.
    pub async fn start_assistant(
        &mut self,
        agent: &str,
        profile: &AgentProfile,
        cwd: &std::path::Path,
        prompt: String,
    ) -> Result<crate::tui::assistant::StartedAssistant, AppError> {
        self.assistants.start(agent, profile, cwd, prompt).await
    }

    pub fn contains_assistant(&self, session: &SessionId) -> bool {
        self.assistants.contains(session)
    }

    pub async fn apply_assistant_model(
        &self,
        session: &SessionId,
        value: Option<&str>,
    ) -> Result<Option<String>, AppError> {
        self.assistants.apply_model(session, value).await
    }

    pub fn begin_assistant_prompt(&self, session: &SessionId) -> Result<(), AppError> {
        self.assistants.begin_prompt(session)
    }

    pub fn send_assistant_follow_up(
        &self,
        session: &SessionId,
        text: impl Into<String>,
    ) -> Result<(), AppError> {
        self.assistants.send(session, text)
    }

    pub async fn close_assistant(&mut self, session: &SessionId) -> Option<SessionId> {
        self.assistants.close(session).await
    }
}

/// The outcome a closing session reports. A session closed while its turn was
/// running counts as cancelled, even if the agent never answered.
fn close_outcome(outcome: Option<&RunOutcome>) -> RunOutcome {
    match outcome {
        Some(RunOutcome::Failed(message)) => RunOutcome::failed(message.clone()),
        Some(RunOutcome::Finished(reason)) => RunOutcome::finished(reason.clone()),
        None => RunOutcome::finished("cancelled"),
    }
}

/// Closes a run whose launch failed and returns the error to report. The
/// worktree is released when the run did no work in it.
fn fail_launch(repo: &dyn Repository, run_id: i64, agent: &str, error: AppError) -> AppError {
    if let Err(failure) = runs::fail_run(repo, run_id, agent, &error.user_message()) {
        tracing::warn!(%failure, run = run_id, "cannot record the failed agent launch");
    }
    error
}

/// Negociates the protocol and creates a session in `cwd`, injecting the MCP
/// servers the agent must connect to. Kept apart so the caller can shut the
/// process down when either step fails.
pub(crate) async fn open_session(
    client: &AcpClient,
    cwd: &Path,
    mcp_servers: Vec<McpServer>,
) -> Result<crate::acp::protocol::NewSessionResponse, AppError> {
    client.initialize().await?;
    client
        .new_session_response_with(NewSessionRequest {
            cwd: cwd.to_string_lossy().into_owned(),
            mcp_servers,
        })
        .await
}

/// Starts a turn, reserving the next turn number.
fn start_turn(ctx: Arc<SessionContext>, prompt: String, actor: Actor) {
    // A follow-up on an `InReview` task reopens it while the agent works; an
    // initial prompt was already marked when its run opened. A refused
    // transition must not write a transcript entry, announce a turn or prompt
    // the agent.
    if let Err(error) = runs::mark_started(ctx.repo.as_ref(), ctx.task_id) {
        tracing::warn!(%error, task = ctx.task_id, "cannot mark the task in progress for the turn");
        return;
    }
    let turn = {
        let mut state = lock(&ctx.state);
        if state.closing || state.finished {
            return;
        }
        // A concurrent follow-up already started a turn: the queued prompt
        // waits for it instead of running a second prompt in parallel.
        if state.active {
            state.queue.push_front(prompt);
            return;
        }
        state.turn += 1;
        state.active = true;
        state.cancel_requested = false;
        state.turn
    };
    start_reserved_turn(ctx, prompt, actor, turn);
}

/// Starts a turn whose number the caller already reserved and whose task was
/// already validated and marked `in_progress`.
fn start_reserved_turn(ctx: Arc<SessionContext>, prompt: String, actor: Actor, turn: u32) {
    {
        let mut state = lock(&ctx.state);
        if state.closing || state.finished {
            return;
        }
        state.active = true;
        state.cancel_requested = false;
    }
    write_entry(
        &ctx,
        turn,
        actor,
        if actor == Actor::Pmp {
            EntryType::Prompt
        } else {
            EntryType::FollowUp
        },
        json!({ "text": prompt }),
    );
    let _ = ctx
        .sender
        .send(TuiEvent::AgentTurnStarted(Box::new(AgentTurnStarted {
            session: ctx.session.clone(),
            agent: ctx.agent.clone(),
            task_id: ctx.task_id,
            turn,
        })));
    tokio::spawn(run_turn(ctx, prompt, turn));
}

/// Runs one prompt turn, forwarding updates and reporting its end.
async fn run_turn(ctx: Arc<SessionContext>, prompt: String, turn: u32) {
    let mut writer = ctx
        .transcript_path
        .as_ref()
        .and_then(|path| transcript::Writer::open(path, ctx.run_id, ctx.secrets.clone()).ok());
    let mut events = ctx.client.subscribe();
    let mut transcript = String::new();
    let turn_future = ctx.client.prompt(&ctx.session, prompt);
    tokio::pin!(turn_future);
    let result = loop {
        tokio::select! {
            result = &mut turn_future => break result,
            event = events.recv() => match event {
                Ok(AcpEvent::Update(update)) => {
                    if let Some(file) = writer.as_mut() {
                        file.append_update(turn, &update);
                    }
                    push_agent_text(&mut transcript, &update);
                    record_agent_text(&ctx, &update);
                    record_config_update(&ctx, &update);
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                // The connection ended; the prompt future already owns the
                // matching error and resolves right away.
                Err(RecvError::Closed) => break turn_future.as_mut().await,
            },
        }
    };
    // The response is read after every update, but the broadcast subscriber
    // may still have messages queued: drain them so the closing note includes
    // the agent's complete last message.
    while let Ok(event) = events.try_recv() {
        if let AcpEvent::Update(update) = event {
            if let Some(file) = writer.as_mut() {
                file.append_update(turn, &update);
            }
            push_agent_text(&mut transcript, &update);
            record_agent_text(&ctx, &update);
            record_config_update(&ctx, &update);
        }
    }
    let outcome = match result {
        Ok(stop_reason) => RunOutcome::finished(stop_reason.as_str()),
        Err(error) => RunOutcome::failed(error.user_message()),
    };
    let session_closed = matches!(outcome, RunOutcome::Failed(_)) || ctx.client.is_closed();
    if let Some(file) = writer.as_mut() {
        let (kind, stop_reason, message) = match &outcome {
            RunOutcome::Finished(reason) => ("finished", Some(reason.as_str()), None),
            RunOutcome::Failed(message) => ("failed", None, Some(message.as_str())),
        };
        file.append(
            turn,
            Actor::System,
            EntryType::TurnEnd,
            json!({ "outcome": kind, "stop_reason": stop_reason, "message": message }),
        );
    }

    let (already_closing, queued, move_to_review) = {
        let mut state = lock(&ctx.state);
        let already_closing = state.closing;
        let move_to_review = !already_closing
            && !state.cancel_requested
            && matches!(outcome, RunOutcome::Finished(_))
            && !outcome.is_cancelled();
        state.active = false;
        state.last_outcome = Some(outcome.clone());
        if session_closed {
            state.closing = true;
        }
        (already_closing, state.queue.len(), move_to_review)
    };
    if move_to_review && let Err(error) = runs::mark_in_review(ctx.repo.as_ref(), ctx.task_id) {
        tracing::warn!(%error, task = ctx.task_id, "cannot mark the task in review after the turn");
    }
    if already_closing {
        return;
    }
    let _ = ctx
        .sender
        .send(TuiEvent::AgentFinished(Box::new(AgentTurnFinished {
            session: ctx.session.clone(),
            agent: ctx.agent.clone(),
            task_id: ctx.task_id,
            run_id: ctx.run_id,
            turn,
            outcome,
            transcript,
            session_closed,
            queued,
        })));
    if !session_closed {
        let next = {
            let mut state = lock(&ctx.state);
            if state.closing || state.finished {
                None
            } else {
                state.queue.pop_front()
            }
        };
        if let Some(next) = next {
            start_turn(ctx.clone(), next, Actor::User);
        }
    }
}

fn write_entry(
    ctx: &SessionContext,
    turn: u32,
    actor: Actor,
    entry_type: EntryType,
    payload: serde_json::Value,
) {
    if let Some(path) = &ctx.transcript_path
        && let Ok(mut writer) = transcript::Writer::open(path, ctx.run_id, ctx.secrets.clone())
    {
        writer.append(turn, actor, entry_type, payload);
    }
}

/// Routes an agent's permission request to the loop and waits for the answer.
///
/// The loop owns the allowlist and the dialog, so this handler only forwards
/// the request and records the outcome in the session transcript. Permissions
/// are operational detail: they belong to the run history, not to the task's
/// notes, which C19 keeps for milestones, decisions and verification. If the
/// loop is gone, or the answer channel is dropped (the turn was cancelled or
/// finished), the request is cancelled and that is recorded too.
fn permission_handler(ctx: Arc<SessionContext>) -> PermissionHandler {
    Arc::new(move |request: PermissionRequest| {
        let ctx = ctx.clone();
        Box::pin(async move {
            let tool_kind = request.tool_kind.clone();
            let title = request.title.clone();
            let (reply, answer) = PermissionReply::new();
            let ask = PermissionAsk {
                session: ctx.session.clone(),
                agent: ctx.agent.clone(),
                task_id: ctx.task_id,
                project_id: ctx.project_id,
                request,
                reply,
            };
            if ctx
                .sender
                .send(TuiEvent::Permission(Box::new(ask)))
                .is_err()
            {
                record_permission(ctx.as_ref(), &tool_kind, &title, None);
                return None;
            }
            let decision = answer.await.ok().flatten();
            record_permission(ctx.as_ref(), &tool_kind, &title, decision);
            decision
        })
    })
}

/// Appends one permission decision to the transcript. Transcripts are best
/// effort: a run without one keeps going and the decision still reaches the
/// agent.
fn record_permission(
    ctx: &SessionContext,
    tool_kind: &str,
    title: &str,
    decision: Option<Decision>,
) {
    if ctx.transcript_path.is_none() {
        return;
    }
    let turn = lock(&ctx.state).turn.max(1);
    let decision = match decision {
        Some(Decision::AllowOnce) => "allowed once",
        Some(Decision::AllowAlways) => "allowed always",
        Some(Decision::Deny) => "denied",
        None => "cancelled",
    };
    write_entry(
        ctx,
        turn,
        Actor::System,
        EntryType::Permission,
        json!({
            "tool_kind": tool_kind,
            "title": title,
            "decision": decision,
        }),
    );
}

/// Keeps the session-wide agent text current while the turn runs, so closing
/// in the middle of one still writes the partial output to the note.
fn record_agent_text(ctx: &SessionContext, notification: &SessionUpdateNotification) {
    let SessionUpdate::AgentMessageChunk { content, .. } = &notification.update else {
        return;
    };
    let Some(text) = content.as_text() else {
        return;
    };
    lock(&ctx.state).push_agent_text(text);
}

/// Keeps the session's configuration state current when the agent announces a
/// change (ACP `config_option_update`). The full list is replaced, as the
/// protocol requires, and the effective model is persisted when it changed.
fn record_config_update(ctx: &SessionContext, notification: &SessionUpdateNotification) {
    let SessionUpdate::ConfigOptionUpdate { config_options } = &notification.update else {
        return;
    };
    let model = models::effective_model(config_options);
    let changed = {
        let mut state = lock(&ctx.state);
        state.config_options = config_options.clone();
        let changed = state.model != model;
        state.model = model.clone();
        changed
    };
    if changed
        && let Err(error) = runs::attach_model(ctx.repo.as_ref(), ctx.run_id, model.as_deref())
    {
        tracing::warn!(%error, run = ctx.run_id, "cannot record the updated model");
    }
}

/// Appends one agent message chunk to the turn transcript, keeping the most
/// recent bytes. The tail matters: the closing summary is the last thing a
/// well-behaved agent writes.
fn push_agent_text(transcript: &mut String, notification: &SessionUpdateNotification) {
    let SessionUpdate::AgentMessageChunk { content, .. } = &notification.update else {
        return;
    };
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
}

/// Forwards the client's updates into the TUI channel until the connection
/// closes or the loop is gone.
fn bridge(
    agent: &str,
    session: &SessionId,
    client: AcpClient,
    sender: &UnboundedSender<TuiEvent>,
) -> JoinHandle<()> {
    let mut events = client.subscribe();
    let agent = agent.to_string();
    let session = session.clone();
    let sender = sender.clone();
    tokio::spawn(async move {
        // An agent that already died before the UI started listening would
        // never publish again: report its closure and stop.
        if let Some(reason) = client.closed_reason() {
            let event = AcpEvent::Closed { reason };
            let _ = sender.send(TuiEvent::Agent(Box::new(AgentEvent {
                session,
                agent,
                event,
            })));
            return;
        }
        loop {
            match events.recv().await {
                Ok(event) => {
                    let forwarded = TuiEvent::Agent(Box::new(AgentEvent {
                        session: session.clone(),
                        agent: agent.clone(),
                        event,
                    }));
                    if sender.send(forwarded).is_err() {
                        return;
                    }
                }
                Err(RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        skipped,
                        session = %session,
                        "agent updates dropped by a slow TUI"
                    );
                }
                Err(RecvError::Closed) => return,
            }
        }
    })
}

/// Locks the turn state, recovering from a poisoned lock: the guarded data
/// stays consistent even if a holder panicked.
fn lock<T>(mutex: &StdMutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use serde_json::json;

    use crate::acp::sim::{self, SimOptions};
    use crate::db::repository::{
        NoteRepository, ProjectRepository, RepositoryPolicy, RunRepository, TaskRepository,
    };
    use crate::db::stub::StubRepository;
    use crate::domain::agent_run::{AgentRunStatus, CleanupState};
    use crate::domain::task::{Priority, Status};
    use crate::tui::events::{EventSource, TuiEvent, TuiEvents};

    use super::*;

    fn deadline() -> Duration {
        Duration::from_millis(50)
    }

    /// One text chunk, so a bridge has something to forward.
    fn one_update() -> SimOptions {
        SimOptions {
            updates: vec![json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "working" },
            })],
            ..SimOptions::default()
        }
    }

    async fn session_with(
        options: SimOptions,
    ) -> (AcpClient, SessionId, tempfile::TempDir, sim::SimAgent) {
        let (client, agent) = sim::spawn(options).await;
        client.initialize().await.expect("the agent initializes");
        let workspace = tempfile::tempdir().expect("a workspace");
        let session = client
            .new_session(workspace.path())
            .await
            .expect("a session");
        (client, session, workspace, agent)
    }

    async fn next_event(events: &mut TuiEvents) -> TuiEvent {
        tokio::time::timeout(Duration::from_secs(5), events.next_event())
            .await
            .expect("an event arrives")
            .expect("the channel is open")
    }

    fn turn_of(event: &TuiEvent) -> Option<u32> {
        match event {
            TuiEvent::AgentTurnStarted(started) => Some(started.turn),
            _ => None,
        }
    }

    async fn next_finished(events: &mut TuiEvents) -> AgentTurnFinished {
        loop {
            match next_event(events).await {
                TuiEvent::AgentFinished(finished) => return *finished,
                TuiEvent::Agent(_) | TuiEvent::Tick | TuiEvent::AgentTurnStarted(_) => {}
                other => panic!("unexpected TUI event: {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn agent_progress_reaches_the_tui_channel() {
        let (client, session, _workspace, _agent) = session_with(one_update()).await;
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender());
        sessions.register("claude", session.clone(), client.clone());
        assert!(sessions.contains(&session));
        assert_eq!(sessions.len(), 1);

        let turn = tokio::spawn({
            let client = client.clone();
            let session = session.clone();
            async move { client.prompt(&session, "go").await }
        });
        let event = next_event(&mut events).await;
        match event {
            TuiEvent::Agent(event) => {
                assert_eq!(event.session, session);
                assert_eq!(event.agent, "claude");
                match event.event {
                    crate::acp::AcpEvent::Update(notification) => {
                        assert_eq!(notification.text(), Some("working"));
                    }
                    other => panic!("unexpected agent event: {other:?}"),
                }
            }
            other => panic!("unexpected TUI event: {other:?}"),
        }
        assert!(turn.await.unwrap().unwrap().is_end_turn());
        sessions.cancel_all().await;
    }

    #[tokio::test]
    async fn cancel_all_cancels_and_stops_every_agent() {
        let options = SimOptions {
            wait_for_cancel: true,
            ..one_update()
        };
        let (client, session, _workspace, mut agent) = session_with(options).await;
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender());
        sessions.register("claude", session.clone(), client.clone());

        let turn = tokio::spawn({
            let client = client.clone();
            let session = session.clone();
            async move { client.prompt(&session, "go").await }
        });
        // The agent streams one update before waiting for the cancel, so the
        // turn is really in flight when the TUI closes.
        let _ = next_event(&mut events).await;

        sessions.cancel_all().await;

        assert!(sessions.is_empty());
        assert!(!sessions.contains(&session));
        assert!(client.is_closed(), "the connection is closed");
        assert!(agent.finished().await, "the agent process ended");
        assert!(agent.was_cancelled(), "the agent was asked to stop");
        let _ = turn.await;
    }

    #[tokio::test]
    async fn removing_a_session_stops_forwarding_and_returns_the_client() {
        let (client, session, _workspace, _agent) = session_with(one_update()).await;
        let events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender());
        sessions.register("claude", session.clone(), client.clone());
        let names: Vec<(&str, String)> = sessions
            .running()
            .map(|(agent, session)| (agent, session.to_string()))
            .collect();
        assert_eq!(names, vec![("claude", session.to_string())]);

        let removed = sessions.remove(&session).expect("the session is removed");
        assert!(sessions.is_empty());
        assert!(!sessions.contains(&session));
        assert!(removed.initialize().await.is_ok());
        removed.shutdown().await;
    }

    #[tokio::test]
    async fn a_session_that_died_before_the_bridge_started_reports_it() {
        let (client, session, _workspace, _agent) = session_with(one_update()).await;
        // The connection ends before the TUI starts listening.
        client.shutdown().await;
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender());
        sessions.register("claude", session.clone(), client.clone());

        let event = next_event(&mut events).await;
        match event {
            TuiEvent::Agent(event) => {
                assert_eq!(event.session, session);
                assert!(matches!(event.event, crate::acp::AcpEvent::Closed { .. }));
            }
            other => panic!("unexpected TUI event: {other:?}"),
        }
        sessions.cancel_all().await;
    }

    #[tokio::test]
    async fn closing_an_empty_registry_is_harmless() {
        let events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender());
        sessions.cancel_all().await;
        assert!(sessions.is_empty());
        assert_eq!(sessions.len(), 0);
        assert!(sessions.remove(&SessionId::new("nope")).is_none());
        assert!(sessions.close(&SessionId::new("nope")).await.is_none());
    }

    fn workspace_task() -> (Arc<StubRepository>, i64, tempfile::TempDir) {
        let repo = Arc::new(StubRepository::default());
        let workspace = tempfile::tempdir().expect("a workspace");
        crate::workspace::test_support::repo_with_commit(workspace.path());
        let project = repo
            .create_project("Alpha", "", Some(workspace.path().to_str().unwrap()))
            .unwrap();
        let project_id = project.id.unwrap();
        let version_id = repo.default_version_id(project_id).unwrap();
        let task_id = repo
            .create_task(
                project_id,
                version_id,
                "Implement C3",
                "",
                Status::Todo,
                Priority::High,
            )
            .unwrap()
            .id
            .unwrap();
        (repo, task_id, workspace)
    }

    #[tokio::test]
    async fn usage_updates_are_forwarded_and_persisted_in_the_transcript() {
        let (repo, task_id, workspace) = workspace_task();
        let (client, _agent) = sim::spawn(SimOptions {
            updates: vec![
                json!({
                    "sessionUpdate": "usage_update",
                    "used": 12300,
                    "size": 200000,
                    "cost": { "amount": 0.25, "currency": "USD" },
                }),
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "Done" },
                }),
            ],
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let session = client.new_session(workspace.path()).await.unwrap();
        let runs_dir = tempfile::tempdir().expect("a runs directory");
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender()).with_runs_dir(runs_dir.path());

        sessions
            .start_prompt(
                client.clone(),
                session.clone(),
                "claude",
                task_id,
                "implement it".to_string(),
                repo.clone(),
            )
            .expect("the turn starts");

        let mut usage = None;
        let finished = loop {
            match next_event(&mut events).await {
                TuiEvent::Agent(event) => {
                    if let crate::acp::AcpEvent::Update(notification) = &event.event
                        && let crate::acp::SessionUpdate::UsageUpdate { used, size, cost } =
                            &notification.update
                    {
                        usage = Some((*used, *size, cost.clone()));
                    }
                }
                TuiEvent::AgentFinished(finished) => break *finished,
                TuiEvent::Tick | TuiEvent::AgentTurnStarted(_) => {}
                other => panic!("unexpected TUI event: {other:?}"),
            }
        };

        assert_eq!(
            usage,
            Some((
                12_300,
                200_000,
                Some(crate::acp::Cost {
                    amount: 0.25,
                    currency: "USD".to_string(),
                })
            ))
        );
        assert_eq!(finished.transcript, "Done");

        let history = repo.list_agent_runs(task_id).unwrap();
        let path = history[0]
            .transcript_path
            .as_deref()
            .expect("the transcript is linked");
        let jsonl = std::fs::read_to_string(path).unwrap();
        assert!(
            jsonl.lines().any(|line| {
                serde_json::from_str::<serde_json::Value>(line).is_ok_and(|entry| {
                    entry["payload"]["update"]["sessionUpdate"] == "usage_update"
                        && entry["payload"]["update"]["used"] == 12_300
                        && entry["payload"]["update"]["size"] == 200_000
                })
            }),
            "usage update persisted in transcript: {jsonl}"
        );
        assert!(
            transcript::messages(&jsonl)
                .iter()
                .all(|message| !message.text.contains("12300")),
            "usage updates are not rendered as chat messages"
        );
    }

    #[tokio::test]
    async fn start_prompt_marks_in_progress_and_records_a_versioned_transcript() {
        let (repo, task_id, workspace) = workspace_task();
        let (client, mut agent) = sim::spawn(SimOptions {
            updates: vec![
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "Implemented" },
                }),
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": " and tested." },
                }),
            ],
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let session = client.new_session(workspace.path()).await.unwrap();
        let runs_dir = tempfile::tempdir().expect("a runs directory");
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender()).with_runs_dir(runs_dir.path());

        sessions
            .start_prompt(
                client.clone(),
                session.clone(),
                "claude",
                task_id,
                "implement it".to_string(),
                repo.clone(),
            )
            .expect("the turn starts");

        let started = next_event(&mut events).await;
        assert_eq!(turn_of(&started), Some(1), "{started:?}");
        let finished = next_finished(&mut events).await;
        assert_eq!(finished.session, session);
        assert_eq!(finished.task_id, task_id);
        assert_eq!(finished.turn, 1);
        assert_eq!(finished.transcript, "Implemented and tested.");
        assert!(!finished.session_closed);
        assert_eq!(finished.queued, 0);

        let history = repo.list_agent_runs(task_id).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].id, Some(finished.run_id));
        assert_eq!(history[0].status, AgentRunStatus::Running);
        let transcript_path = history[0]
            .transcript_path
            .as_deref()
            .expect("the transcript is linked");
        assert_eq!(
            std::path::Path::new(transcript_path),
            runs_dir.path().join(format!("{}.jsonl", finished.run_id))
        );
        let transcript = std::fs::read_to_string(transcript_path).unwrap();
        for expected in [
            "\"type\":\"session_open\"",
            "\"type\":\"prompt\"",
            "\"actor\":\"agent\"",
            "\"type\":\"turn_end\"",
        ] {
            assert!(
                transcript.contains(expected),
                "missing {expected}: {transcript}"
            );
        }
        assert_eq!(
            repo.get_task(task_id).unwrap().status,
            crate::domain::task::Status::InReview
        );
        let prompt = agent.prompt_params().expect("session/prompt was sent");
        assert_eq!(prompt["prompt"][0]["text"], "implement it");

        let closed = sessions.close(&session).await.expect("the run closes");
        assert_eq!(closed.turns, 1);
        assert_eq!(closed.status, AgentRunStatus::Finished);
        assert_eq!(
            repo.list_agent_runs(task_id).unwrap()[0].status,
            AgentRunStatus::Finished
        );
        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].content.contains("Implemented and tested."));
        assert!(
            !notes[0].content.contains("implement it"),
            "the prompt is not agent text"
        );
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn follow_ups_keep_the_session_and_run_a_new_turn() {
        let (repo, task_id, workspace) = workspace_task();
        let (client, mut agent) = sim::spawn(SimOptions {
            updates: vec![json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "first" },
            })],
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let session = client.new_session(workspace.path()).await.unwrap();
        let runs_dir = tempfile::tempdir().unwrap();
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender()).with_runs_dir(runs_dir.path());
        sessions
            .start_prompt(
                client.clone(),
                session.clone(),
                "claude",
                task_id,
                "implement it".to_string(),
                repo.clone(),
            )
            .unwrap();
        let _ = next_event(&mut events).await; // turn started
        let first = next_finished(&mut events).await;
        assert_eq!(first.turn, 1);
        assert_eq!(
            repo.get_task(task_id).unwrap().status,
            Status::InReview,
            "a successful turn hands the task over for review"
        );

        assert_eq!(
            sessions
                .send_follow_up(&session, "also run the tests")
                .unwrap(),
            FollowUp::Sent
        );
        assert_eq!(
            repo.get_task(task_id).unwrap().status,
            Status::InProgress,
            "starting a follow-up on an in-review task reopens it"
        );
        let started = next_event(&mut events).await;
        assert_eq!(turn_of(&started), Some(2), "{started:?}");
        let second = next_finished(&mut events).await;
        assert_eq!(second.turn, 2);
        assert_eq!(second.run_id, first.run_id);
        assert_eq!(
            repo.get_task(task_id).unwrap().status,
            Status::InReview,
            "the follow-up finishes in review again"
        );
        assert_eq!(
            agent.prompt_params().unwrap()["prompt"][0]["text"],
            "also run the tests"
        );

        let transcript = std::fs::read_to_string(
            repo.list_agent_runs(task_id).unwrap()[0]
                .transcript_path
                .clone()
                .unwrap(),
        )
        .unwrap();
        assert!(
            transcript.contains("\"type\":\"follow_up\""),
            "{transcript}"
        );
        assert!(transcript.contains("\"turn\":2"), "{transcript}");

        // One run row for the whole session, finished once at close.
        let history = repo.list_agent_runs(task_id).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].status, AgentRunStatus::Running);
        let closed = sessions.close(&session).await.unwrap();
        assert!(closed.summary.contains("Turns: 2"), "{}", closed.summary);
        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].content.contains("first"), "{notes:?}");
        assert!(
            !notes[0].content.contains("also run the tests"),
            "the closing note keeps only the agent's text: {notes:?}"
        );
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn a_follow_up_written_while_the_agent_works_is_queued_and_sent_after() {
        let (repo, task_id, workspace) = workspace_task();
        let (client, mut agent) = sim::spawn(SimOptions {
            updates: vec![json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "working" },
            })],
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let session = client.new_session(workspace.path()).await.unwrap();
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender());
        sessions
            .start_prompt(
                client.clone(),
                session.clone(),
                "claude",
                task_id,
                "implement it".to_string(),
                repo.clone(),
            )
            .unwrap();

        assert_eq!(
            sessions.send_follow_up(&session, "and test it").unwrap(),
            FollowUp::Queued
        );
        // The first turn ends, the queued one starts on its own.
        let first = next_finished(&mut events).await;
        assert_eq!(first.queued, 1);
        let started = next_event(&mut events).await;
        assert_eq!(turn_of(&started), Some(2), "{started:?}");
        let second = next_finished(&mut events).await;
        assert_eq!(second.turn, 2);
        assert_eq!(
            agent.prompt_params().unwrap()["prompt"][0]["text"],
            "and test it"
        );
        sessions.close(&session).await.unwrap();
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn closing_before_the_first_turn_ends_cancels_and_keeps_the_partial_output() {
        let (repo, task_id, workspace) = workspace_task();
        let (client, mut agent) = sim::spawn(SimOptions {
            updates: vec![json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "working" },
            })],
            wait_for_cancel: true,
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let session = client.new_session(workspace.path()).await.unwrap();
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender());
        sessions
            .start_prompt(
                client.clone(),
                session.clone(),
                "claude",
                task_id,
                "implement it".to_string(),
                repo.clone(),
            )
            .unwrap();
        // Wait for the first update: the turn is really in flight.
        loop {
            if let TuiEvent::Agent(event) = next_event(&mut events).await {
                assert!(matches!(event.event, crate::acp::AcpEvent::Update(_)));
                break;
            }
        }

        let closed = sessions.close(&session).await.expect("the session closes");
        assert_eq!(closed.status, AgentRunStatus::Cancelled);
        assert!(closed.summary.contains("cancelled"));
        assert!(agent.finished().await, "agent task ended");
        assert!(agent.was_cancelled());
        let run = repo.list_agent_runs(task_id).unwrap().remove(0);
        assert_eq!(run.status, AgentRunStatus::Cancelled);
        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].content.contains("working"), "{notes:?}");
        assert_eq!(repo.get_task(task_id).unwrap().status, Status::InProgress);
    }

    #[tokio::test]
    async fn a_failed_connection_closes_the_session_and_finishes_the_run_once() {
        let (repo, task_id, workspace) = workspace_task();
        let (client, mut agent) = sim::spawn(SimOptions {
            die_on_prompt: true,
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let session = client.new_session(workspace.path()).await.unwrap();
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender());
        sessions
            .start_prompt(
                client.clone(),
                session.clone(),
                "claude",
                task_id,
                "implement it".to_string(),
                repo.clone(),
            )
            .unwrap();

        let finished = next_finished(&mut events).await;
        assert!(finished.session_closed);
        assert!(matches!(
            finished.outcome,
            crate::tui::events::AgentRunOutcome::Failed(_)
        ));
        let closed = sessions.close(&session).await.expect("the session closes");
        assert_eq!(closed.status, AgentRunStatus::Failed);
        assert_eq!(sessions.len(), 0);
        assert!(sessions.close(&session).await.is_none());
        // The note is written once even if finish is retried.
        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn start_task_reports_an_unavailable_agent_and_leaves_the_task_untouched() {
        let (repo, task_id, workspace) = workspace_task();
        let prepared =
            crate::application::runs::prepare(repo.as_ref(), task_id).expect("a valid run");
        let profile = crate::config::AgentProfile {
            command: "/definitely/not/a/pmp/agent".to_string(),
            args: Vec::new(),
            env: Default::default(),
            model: None,
        };
        let events = TuiEvents::detached(None, deadline());
        let worktrees = tempfile::tempdir().unwrap();
        let mut sessions = AgentSessions::new(events.sender()).with_worktrees_dir(worktrees.path());

        let error = sessions
            .start_task("missing", &profile, &prepared, repo.clone())
            .await
            .expect_err("the binary does not exist");

        assert!(matches!(
            error,
            crate::domain::error::AppError::AgentUnavailable(_)
        ));
        assert_eq!(
            repo.get_task(task_id).unwrap().status,
            Status::Todo,
            "a failed launch must not mark the task in progress"
        );
        assert!(sessions.is_empty());
        // The run is kept as failed, and its untouched worktree is released.
        let runs = repo.list_agent_runs(task_id).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, AgentRunStatus::Failed);
        let workspace_state = runs[0].workspace.as_ref().map(|w| w.state);
        assert_eq!(
            workspace_state,
            Some(crate::domain::agent_run::CleanupState::BranchRemoved)
        );
        assert!(!worktrees.path().join("run-1").exists());
        drop(workspace);
    }

    #[tokio::test]
    async fn applying_a_model_updates_the_session_and_the_run_before_the_prompt() {
        let (repo, task_id, workspace) = workspace_task();
        let (client, mut agent) = sim::spawn(SimOptions {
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
            updates: vec![json!({
                "sessionUpdate": "config_option_update",
                "configOptions": [{
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "haiku",
                    "options": [
                        { "value": "sonnet", "name": "Sonnet" },
                        { "value": "opus", "name": "Opus" },
                        { "value": "haiku", "name": "Haiku" }
                    ]
                }]
            })],
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let response = client.new_session_response(workspace.path()).await.unwrap();
        let session = response.session_id.clone();
        let task = repo.get_task(task_id).unwrap();
        let run =
            crate::application::runs::begin(repo.as_ref(), task_id, "claude", session.as_str())
                .unwrap();
        let run_id = run.id.unwrap();
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender());
        let ctx = Arc::new(SessionContext {
            agent: "claude".to_string(),
            session: session.clone(),
            task_id,
            project_id: task.project_id,
            run_id,
            sender: events.sender(),
            repo: repo.clone(),
            client: client.clone(),
            transcript_path: None,
            secrets: Vec::new(),
            prompt: "implement it".to_string(),
            state: StdMutex::new(TurnState {
                config_options: response.config_options,
                ..TurnState::default()
            }),
        });
        sessions.install(ctx, client.clone());

        // An unavailable model never reaches the agent.
        let error = sessions
            .apply_model(&session, Some("gpt"))
            .await
            .expect_err("the model is not announced");
        assert!(error.user_message().contains("not available"), "{error:?}");
        assert!(agent.set_config_params().is_empty());

        assert_eq!(
            sessions.apply_model(&session, Some("opus")).await.unwrap(),
            Some("opus".to_string())
        );
        let sent = agent.set_config_params();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["configId"], "model");
        assert_eq!(sent[0]["value"], "opus");
        assert_eq!(
            repo.get_agent_run(run_id).unwrap().model.as_deref(),
            Some("opus")
        );

        // The first turn only starts after the model is chosen, exactly once.
        sessions.begin_prompt(&session).unwrap();
        sessions.begin_prompt(&session).unwrap();
        let started = next_event(&mut events).await;
        assert_eq!(turn_of(&started), Some(1), "{started:?}");
        let finished = next_finished(&mut events).await;
        assert_eq!(finished.turn, 1);
        // A `config_option_update` from the agent refreshes the recorded model.
        assert_eq!(
            repo.get_agent_run(run_id).unwrap().model.as_deref(),
            Some("haiku")
        );
        sessions.close(&session).await.expect("the session closes");
        assert_eq!(
            repo.list_agent_runs(task_id).unwrap()[0].model.as_deref(),
            Some("haiku")
        );
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn closure_writes_a_short_structured_note_with_a_run_reference() {
        let (repo, task_id, workspace) = workspace_task();
        let (client, mut agent) = sim::spawn(SimOptions {
            updates: vec![
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "Worked on it.\n\n```pmp-summary\nresult: Done\nchanges:\n" },
                }),
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "- Added the parser\n- Bounded the note\nverification: cargo test\nnext: none\n```" },
                }),
            ],
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let session = client.new_session(workspace.path()).await.unwrap();
        let runs_dir = tempfile::tempdir().expect("a runs directory");
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender()).with_runs_dir(runs_dir.path());
        sessions
            .start_prompt(
                client.clone(),
                session.clone(),
                "claude",
                task_id,
                "implement it".to_string(),
                repo.clone(),
            )
            .unwrap();
        let _ = next_event(&mut events).await; // turn started
        let finished = next_finished(&mut events).await;
        sessions.close(&session).await.expect("the session closes");

        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        let note = &notes[0].content;
        assert!(note.contains("## Result\n\nDone"), "{note}");
        assert!(note.contains("- Added the parser"), "{note}");
        assert!(note.contains("## Verification\n\ncargo test"), "{note}");
        assert!(note.contains("## Next\n\nnone"), "{note}");
        assert!(
            note.contains(&format!(
                "Run #{} · transcript: {}",
                finished.run_id,
                runs_dir
                    .path()
                    .join(format!("{}.jsonl", finished.run_id))
                    .display()
            )),
            "{note}"
        );
        assert!(
            note.len() <= crate::application::runs::MAX_NOTE_BYTES,
            "the note is {} bytes",
            note.len()
        );
        assert!(!note.contains("pmp-summary"), "{note}");
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn permission_decisions_go_to_the_transcript_not_the_task_notes() {
        let (repo, task_id, workspace) = workspace_task();
        let session_id = SessionId::new("sess-sim");
        let (client, mut agent) = sim::spawn(SimOptions {
            updates: vec![json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "Ran the tests." },
            })],
            ask: Some(sim::AgentAsk::permission(&session_id)),
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let session = client.new_session(workspace.path()).await.unwrap();
        let runs_dir = tempfile::tempdir().expect("a runs directory");
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender()).with_runs_dir(runs_dir.path());
        sessions
            .start_prompt(
                client.clone(),
                session.clone(),
                "claude",
                task_id,
                "implement it".to_string(),
                repo.clone(),
            )
            .unwrap();

        let finished = loop {
            match next_event(&mut events).await {
                TuiEvent::Permission(ask) => {
                    assert!(ask.reply.send(Some(Decision::AllowOnce)));
                }
                TuiEvent::AgentFinished(finished) => break *finished,
                TuiEvent::Tick | TuiEvent::AgentTurnStarted(_) | TuiEvent::Agent(_) => {}
                other => panic!("unexpected TUI event: {other:?}"),
            }
        };
        sessions.close(&session).await.expect("the session closes");

        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 1, "only the closing note: {notes:?}");
        assert!(
            !notes[0].content.contains("Permission for"),
            "permissions are not task notes: {notes:?}"
        );
        let transcript_path = repo.list_agent_runs(task_id).unwrap()[0]
            .transcript_path
            .clone()
            .expect("the transcript is linked");
        let transcript = std::fs::read_to_string(transcript_path).unwrap();
        assert!(
            transcript.contains("\"type\":\"permission\""),
            "{transcript}"
        );
        assert!(transcript.contains("allowed once"), "{transcript}");
        assert!(transcript.contains("Run the test suite"), "{transcript}");
        let note = &repo.list_task_notes(task_id).unwrap()[0].content;
        assert!(note.contains("Ran the tests."), "{note}");
        assert_eq!(finished.turn, 1);
        assert!(agent.finished().await);
    }

    struct ResumeFixture {
        repo: Arc<StubRepository>,
        task_id: i64,
        run_id: i64,
        prepared: PreparedResume,
        workspace_path: PathBuf,
        transcript_path: PathBuf,
        _checkout: tempfile::TempDir,
        _worktrees: tempfile::TempDir,
        _runs: tempfile::TempDir,
    }

    /// A terminal, retained run with an existing worktree, a real session id
    /// and a linked transcript path, ready to be resumed.
    fn resume_fixture_with_model(model: Option<&str>) -> ResumeFixture {
        let (repo, task_id, checkout) = workspace_task();
        let worktrees = tempfile::tempdir().unwrap();
        let runs = tempfile::tempdir().unwrap();
        let prepared_run = runs::prepare(repo.as_ref(), task_id).unwrap();
        let run = runs::begin(repo.as_ref(), task_id, "sim", "sess-old").unwrap();
        let run_id = run.id.unwrap();
        let workspace =
            runs::provision(repo.as_ref(), run_id, &prepared_run, worktrees.path()).unwrap();
        if let Some(model) = model {
            repo.set_agent_run_model(run_id, Some(model)).unwrap();
        }
        let transcript_path = runs.path().join(format!("{run_id}.jsonl"));
        repo.set_agent_run_transcript(run_id, transcript_path.to_str().unwrap())
            .unwrap();
        repo.finish_agent_run(
            run_id,
            AgentRunStatus::Failed,
            None,
            "old summary",
            "old note",
        )
        .unwrap();
        let profiles = BTreeMap::from([(
            "sim".to_string(),
            AgentProfile {
                command: "unused".to_string(),
                args: Vec::new(),
                env: BTreeMap::new(),
                model: None,
            },
        )]);
        let prepared = runs::prepare_resume(repo.as_ref(), run_id, &profiles).unwrap();
        ResumeFixture {
            repo,
            task_id,
            run_id,
            prepared,
            workspace_path: workspace.path,
            transcript_path,
            _checkout: checkout,
            _worktrees: worktrees,
            _runs: runs,
        }
    }

    fn resume_fixture() -> ResumeFixture {
        resume_fixture_with_model(None)
    }

    fn resume_sessions(events: &TuiEvents, client: AcpClient, data_dir: &Path) -> AgentSessions {
        AgentSessions::new(events.sender())
            .with_runs_dir(data_dir)
            .with_mcp_executable("/usr/bin/pmp")
            .with_mcp_data_dir(data_dir)
            .with_test_client(client)
    }

    #[tokio::test]
    async fn resume_task_replays_the_conversation_and_reconnects_the_same_mcp_server() {
        let fixture = resume_fixture();
        let load_updates = vec![
            json!({
                "sessionUpdate": "user_message_chunk",
                "content": { "type": "text", "text": "the old question" },
            }),
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "the old answer" },
            }),
        ];
        let (client, mut agent) = sim::spawn(SimOptions {
            load_updates,
            ..SimOptions::default()
        })
        .await;
        let events = TuiEvents::detached(None, deadline());
        let data_dir = tempfile::tempdir().unwrap();
        let mut sessions = resume_sessions(&events, client, data_dir.path());

        let resumed = sessions
            .resume_task(&fixture.prepared, fixture.repo.clone())
            .await
            .expect("the run reopens");

        assert_eq!(resumed.session.as_str(), "sess-old");
        assert_eq!(resumed.run_id, fixture.run_id);
        assert_eq!(resumed.task_id, fixture.task_id);
        assert_eq!(resumed.replay.len(), 2);
        assert_eq!(resumed.replay[1].text(), Some("the old answer"));
        assert!(resumed.warning.is_none());
        assert!(sessions.contains(&resumed.session));
        assert!(sessions.awaiting_reopen(&resumed.session));
        assert!(
            agent.prompt_params().is_none(),
            "reopening never sends a prompt automatically"
        );

        let params = agent.load_session_params().expect("session/load was sent");
        assert_eq!(params["sessionId"], "sess-old");
        let expected_cwd = std::path::absolute(&fixture.workspace_path).unwrap();
        assert_eq!(params["cwd"], expected_cwd.to_string_lossy().as_ref());
        let server = &params["mcpServers"][0];
        assert_eq!(server["name"], "pmp");
        assert_eq!(server["command"], "/usr/bin/pmp");
        assert_eq!(
            server["args"],
            json!([
                "mcp",
                "--project",
                fixture.prepared.project_id.to_string(),
                "--run-id",
                fixture.run_id.to_string(),
                "--task-id",
                fixture.task_id.to_string(),
            ])
        );
        assert_eq!(
            server["env"],
            json!([{
                "name": "PMP_DATA_DIR",
                "value": data_dir.path().to_string_lossy(),
            }])
        );

        // The idle reopened session leaves its persisted row, worktree and
        // note history untouched.
        let row = fixture.repo.get_agent_run(fixture.run_id).unwrap();
        assert_eq!(row.status, AgentRunStatus::Failed);
        assert_eq!(row.summary.as_deref(), Some("old summary"));
        assert_eq!(
            row.workspace.as_ref().map(|workspace| workspace.state),
            Some(CleanupState::Retained)
        );
        assert_eq!(
            fixture.repo.list_task_notes(fixture.task_id).unwrap().len(),
            1
        );

        // The transcript gets the resume marker, never the replayed updates.
        let transcript = std::fs::read_to_string(&fixture.transcript_path).unwrap();
        assert!(
            transcript.contains("\"type\":\"session_resume\""),
            "{transcript}"
        );
        assert!(
            transcript.contains("\"session\":\"sess-old\""),
            "{transcript}"
        );
        assert!(!transcript.contains("the old answer"), "{transcript}");
        assert!(!transcript.contains("the old question"), "{transcript}");

        // Closing before any follow-up writes no note and changes nothing.
        let closed = sessions.close(&resumed.session).await.expect("closes");
        assert_eq!(closed.turns, 0);
        assert_eq!(closed.status, AgentRunStatus::Failed);
        assert_eq!(closed.summary, "old summary");
        let row = fixture.repo.get_agent_run(fixture.run_id).unwrap();
        assert_eq!(row.status, AgentRunStatus::Failed);
        assert_eq!(row.summary.as_deref(), Some("old summary"));
        assert_eq!(
            row.workspace.as_ref().map(|workspace| workspace.state),
            Some(CleanupState::Retained)
        );
        assert_eq!(
            fixture.repo.list_task_notes(fixture.task_id).unwrap().len(),
            1
        );
        assert_eq!(
            std::fs::read_to_string(&fixture.transcript_path).unwrap(),
            transcript,
            "closing without a follow-up does not append a close entry"
        );
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn resume_task_replays_more_updates_than_the_broadcast_buffer() {
        const HISTORY: usize = 1500;
        let fixture = resume_fixture();
        let load_updates: Vec<_> = (0..HISTORY)
            .map(|index| {
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": format!("history {index}") },
                })
            })
            .collect();
        let (client, mut agent) = sim::spawn(SimOptions {
            load_updates,
            ..SimOptions::default()
        })
        .await;
        let events = TuiEvents::detached(None, deadline());
        let data_dir = tempfile::tempdir().unwrap();
        let mut sessions = resume_sessions(&events, client, data_dir.path());

        let resumed = sessions
            .resume_task(&fixture.prepared, fixture.repo.clone())
            .await
            .expect("the run reopens with the complete replay");

        assert_eq!(resumed.replay.len(), HISTORY);
        for (index, update) in resumed.replay.iter().enumerate() {
            assert_eq!(update.text(), Some(format!("history {index}").as_str()));
        }
        let transcript = std::fs::read_to_string(&fixture.transcript_path).unwrap();
        assert!(transcript.contains("\"type\":\"session_resume\""));
        assert!(
            !transcript.contains("history 0") && !transcript.contains("history 1499"),
            "the replay stays out of the historical JSONL: {transcript}"
        );

        let closed = sessions.close(&resumed.session).await.expect("closes");
        assert_eq!(closed.turns, 0);
        assert!(agent.finished().await);
    }

    fn model_config_options(current: &str, values: &[&str]) -> Vec<serde_json::Value> {
        vec![json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": current,
            "options": values
                .iter()
                .map(|value| json!({ "value": value, "name": value }))
                .collect::<Vec<_>>(),
        })]
    }

    #[tokio::test]
    async fn resume_task_applies_the_saved_model_when_still_available() {
        let fixture = resume_fixture_with_model(Some("opus"));
        let (client, mut agent) = sim::spawn(SimOptions {
            config_options: model_config_options("sonnet", &["sonnet", "opus"]),
            ..SimOptions::default()
        })
        .await;
        let events = TuiEvents::detached(None, deadline());
        let data_dir = tempfile::tempdir().unwrap();
        let mut sessions = resume_sessions(&events, client, data_dir.path());

        let resumed = sessions
            .resume_task(&fixture.prepared, fixture.repo.clone())
            .await
            .expect("the run reopens");

        assert_eq!(resumed.model.as_deref(), Some("opus"));
        assert!(resumed.warning.is_none());
        let sent = agent.set_config_params();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["configId"], "model");
        assert_eq!(sent[0]["value"], "opus");
        let row = fixture.repo.get_agent_run(fixture.run_id).unwrap();
        assert_eq!(row.model.as_deref(), Some("opus"));
        assert_eq!(row.status, AgentRunStatus::Failed);
        assert_eq!(
            row.workspace.as_ref().map(|workspace| workspace.state),
            Some(CleanupState::Retained)
        );

        sessions.close(&resumed.session).await;
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn resume_task_keeps_the_restored_model_and_warns_when_saved_is_gone() {
        let fixture = resume_fixture_with_model(Some("gone"));
        let (client, mut agent) = sim::spawn(SimOptions {
            config_options: model_config_options("sonnet", &["sonnet", "opus"]),
            ..SimOptions::default()
        })
        .await;
        let events = TuiEvents::detached(None, deadline());
        let data_dir = tempfile::tempdir().unwrap();
        let mut sessions = resume_sessions(&events, client, data_dir.path());

        let resumed = sessions
            .resume_task(&fixture.prepared, fixture.repo.clone())
            .await
            .expect("the run reopens with the restored model");

        assert_eq!(resumed.model.as_deref(), Some("sonnet"));
        let warning = resumed.warning.expect("the fallback is reported");
        assert!(
            warning.contains("gone") && warning.contains("sonnet"),
            "{warning}"
        );
        assert!(agent.set_config_params().is_empty());
        let row = fixture.repo.get_agent_run(fixture.run_id).unwrap();
        assert_eq!(row.model.as_deref(), Some("gone"));
        assert_eq!(row.status, AgentRunStatus::Failed);
        assert_eq!(
            row.workspace.as_ref().map(|workspace| workspace.state),
            Some(CleanupState::Retained)
        );

        sessions.close(&resumed.session).await;
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn a_failed_resume_shuts_the_agent_down_without_touching_anything() {
        for options in [
            SimOptions {
                fail_load_session: Some("unknown session sess-old".to_string()),
                ..SimOptions::default()
            },
            SimOptions {
                load_session: false,
                ..SimOptions::default()
            },
            SimOptions {
                config_options: model_config_options("sonnet", &["sonnet", "opus"]),
                fail_set_config: Some("model rejected".to_string()),
                ..SimOptions::default()
            },
        ] {
            let fixture = resume_fixture_with_model(if options.fail_set_config.is_some() {
                Some("opus")
            } else {
                None
            });
            std::fs::write(&fixture.transcript_path, "{\"historical\":true}\n").unwrap();
            let before = std::fs::read_to_string(&fixture.transcript_path).unwrap();
            let (client, mut agent) = sim::spawn(options).await;
            let events = TuiEvents::detached(None, deadline());
            let data_dir = tempfile::tempdir().unwrap();
            let mut sessions = resume_sessions(&events, client, data_dir.path());

            let error = sessions
                .resume_task(&fixture.prepared, fixture.repo.clone())
                .await
                .expect_err("the reopen fails");
            let message = error.user_message();
            assert!(
                message.contains("unknown session")
                    || message.contains("loadSession")
                    || message.contains("model rejected"),
                "{message}"
            );
            assert!(sessions.is_empty(), "a failed session is not registered");
            assert!(agent.finished().await, "the agent process is closed");
            let row = fixture.repo.get_agent_run(fixture.run_id).unwrap();
            assert_eq!(row.status, AgentRunStatus::Failed);
            assert_eq!(row.summary.as_deref(), Some("old summary"));
            assert_eq!(
                row.workspace.as_ref().map(|workspace| workspace.state),
                Some(CleanupState::Retained)
            );
            assert!(
                fixture.transcript_path.exists()
                    && std::fs::read_to_string(&fixture.transcript_path).unwrap() == before,
                "a failed reopen leaves the transcript intact"
            );
            assert!(fixture.workspace_path.is_dir());
            assert_eq!(
                fixture.repo.list_task_notes(fixture.task_id).unwrap().len(),
                1
            );
        }
    }

    #[tokio::test]
    async fn the_first_follow_up_reopens_the_row_and_closing_writes_the_new_note() {
        let fixture = resume_fixture();
        let load_updates = vec![json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "old replay" },
        })];
        let updates = vec![json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "new answer" },
        })];
        let (client, mut agent) = sim::spawn(SimOptions {
            load_updates,
            updates,
            ..SimOptions::default()
        })
        .await;
        let mut events = TuiEvents::detached(None, deadline());
        let data_dir = tempfile::tempdir().unwrap();
        let mut sessions = resume_sessions(&events, client, data_dir.path());
        let resumed = sessions
            .resume_task(&fixture.prepared, fixture.repo.clone())
            .await
            .expect("reopens");

        let idle = fixture.repo.get_agent_run(fixture.run_id).unwrap();
        assert_eq!(idle.status, AgentRunStatus::Failed);
        assert_eq!(
            idle.workspace.as_ref().map(|workspace| workspace.state),
            Some(CleanupState::Retained)
        );

        assert_eq!(
            sessions
                .send_follow_up(&resumed.session, "please continue")
                .unwrap(),
            FollowUp::Sent
        );
        let running = fixture.repo.get_agent_run(fixture.run_id).unwrap();
        assert_eq!(running.status, AgentRunStatus::Running);
        assert_eq!(
            running.workspace.as_ref().map(|workspace| workspace.state),
            Some(CleanupState::Active)
        );
        assert!(running.summary.is_none());
        assert_eq!(
            fixture.repo.list_task_notes(fixture.task_id).unwrap().len(),
            1,
            "reopening the row writes no note"
        );

        let finished = next_finished(&mut events).await;
        assert_eq!(finished.turn, 1, "the resumed session starts at turn 1");
        assert_eq!(finished.transcript, "new answer");
        assert_eq!(
            agent.prompt_params().unwrap()["prompt"][0]["text"],
            "please continue"
        );

        let transcript = std::fs::read_to_string(&fixture.transcript_path).unwrap();
        assert!(
            transcript.contains("\"type\":\"session_resume\""),
            "{transcript}"
        );
        assert!(
            transcript.contains("\"type\":\"follow_up\""),
            "{transcript}"
        );
        assert!(transcript.contains("new answer"), "{transcript}");
        assert!(
            !transcript.contains("old replay"),
            "replay is not rewritten to the historical JSONL: {transcript}"
        );

        let closed = sessions.close(&resumed.session).await.expect("closes");
        assert_eq!(closed.turns, 1);
        assert_eq!(closed.status, AgentRunStatus::Finished);
        let row = fixture.repo.get_agent_run(fixture.run_id).unwrap();
        assert_eq!(row.status, AgentRunStatus::Finished);
        assert_eq!(
            row.workspace.as_ref().map(|workspace| workspace.state),
            Some(CleanupState::Retained)
        );
        assert_ne!(row.summary.as_deref(), Some("old summary"));
        let notes = fixture.repo.list_task_notes(fixture.task_id).unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(
            notes.iter().any(|note| note.content.contains("new answer")),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .all(|note| !note.content.contains("old replay")),
            "{notes:?}"
        );
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn a_failed_row_reopen_keeps_the_session_open_without_sending_a_prompt() {
        let fixture = resume_fixture();
        let (client, mut agent) = sim::spawn(SimOptions::default()).await;
        let events = TuiEvents::detached(None, deadline());
        let data_dir = tempfile::tempdir().unwrap();
        let mut sessions = resume_sessions(&events, client, data_dir.path());
        let resumed = sessions
            .resume_task(&fixture.prepared, fixture.repo.clone())
            .await
            .expect("reopens");
        fixture
            .repo
            .set_agent_run_cleanup_state(fixture.run_id, CleanupState::Removed)
            .unwrap();

        let error = sessions
            .send_follow_up(&resumed.session, "please continue")
            .expect_err("the row cannot be reopened");
        assert!(error.user_message().contains("retained"), "{error:?}");
        assert!(agent.prompt_params().is_none(), "no prompt is sent");
        assert!(
            sessions.contains(&resumed.session),
            "the reopened session stays open"
        );
        assert!(sessions.awaiting_reopen(&resumed.session));
        let row = fixture.repo.get_agent_run(fixture.run_id).unwrap();
        assert_eq!(row.status, AgentRunStatus::Failed);
        assert_eq!(
            row.workspace.as_ref().map(|workspace| workspace.state),
            Some(CleanupState::Removed)
        );

        let closed = sessions.close(&resumed.session).await.expect("closes");
        assert_eq!(closed.turns, 0);
        assert_eq!(
            fixture.repo.list_task_notes(fixture.task_id).unwrap().len(),
            1
        );
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn a_done_task_between_load_and_first_follow_up_leaves_everything_untouched() {
        let fixture = resume_fixture();
        let (client, mut agent) = sim::spawn(SimOptions::default()).await;
        let mut events = TuiEvents::detached(None, deadline());
        let data_dir = tempfile::tempdir().unwrap();
        let mut sessions = resume_sessions(&events, client, data_dir.path());
        let resumed = sessions
            .resume_task(&fixture.prepared, fixture.repo.clone())
            .await
            .expect("reopens");
        let transcript_before = std::fs::read_to_string(&fixture.transcript_path).unwrap();

        fixture
            .repo
            .update_task_status(fixture.task_id, Status::Done)
            .unwrap();
        let error = sessions
            .send_follow_up(&resumed.session, "please continue")
            .expect_err("a done task refuses the first follow-up");
        assert!(error.user_message().contains("already done"), "{error:?}");

        assert!(agent.prompt_params().is_none(), "no prompt is sent");
        assert!(
            sessions.contains(&resumed.session),
            "the reopened session stays open"
        );
        assert!(
            sessions.awaiting_reopen(&resumed.session),
            "the row stays terminal until a follow-up is accepted"
        );
        let row = fixture.repo.get_agent_run(fixture.run_id).unwrap();
        assert_eq!(row.status, AgentRunStatus::Failed);
        assert_eq!(row.summary.as_deref(), Some("old summary"));
        assert_eq!(
            row.workspace.as_ref().map(|workspace| workspace.state),
            Some(CleanupState::Retained)
        );
        assert_eq!(
            fixture.repo.get_task(fixture.task_id).unwrap().status,
            Status::Done
        );
        assert_eq!(
            std::fs::read_to_string(&fixture.transcript_path).unwrap(),
            transcript_before,
            "the refused follow-up writes no transcript entry"
        );
        assert!(
            matches!(next_event(&mut events).await, TuiEvent::Tick),
            "the refused follow-up emits no turn-started event"
        );

        let closed = sessions.close(&resumed.session).await.expect("closes");
        assert_eq!(closed.turns, 0);
        let row = fixture.repo.get_agent_run(fixture.run_id).unwrap();
        assert_eq!(row.status, AgentRunStatus::Failed);
        assert_eq!(row.summary.as_deref(), Some("old summary"));
        assert_eq!(
            fixture.repo.list_task_notes(fixture.task_id).unwrap().len(),
            1
        );
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn a_failed_mark_started_refuses_the_follow_up_without_a_prompt() {
        let (repo, task_id, workspace) = workspace_task();
        let (client, mut agent) = sim::spawn(SimOptions {
            updates: vec![json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "first" },
            })],
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let session = client.new_session(workspace.path()).await.unwrap();
        let runs_dir = tempfile::tempdir().unwrap();
        let mut events = TuiEvents::detached(None, deadline());
        let mut sessions = AgentSessions::new(events.sender()).with_runs_dir(runs_dir.path());
        sessions
            .start_prompt(
                client.clone(),
                session.clone(),
                "claude",
                task_id,
                "implement it".to_string(),
                repo.clone(),
            )
            .unwrap();
        let _ = next_event(&mut events).await; // turn started
        let first = next_finished(&mut events).await;
        assert_eq!(first.turn, 1);
        let prompt_before = agent.prompt_params();
        let transcript_path = repo.list_agent_runs(task_id).unwrap()[0]
            .transcript_path
            .clone()
            .unwrap();
        let transcript_before = std::fs::read_to_string(&transcript_path).unwrap();

        repo.update_task_status(task_id, Status::Done).unwrap();
        let error = sessions
            .send_follow_up(&session, "also run the tests")
            .expect_err("a done task refuses the follow-up");
        assert!(error.user_message().contains("already done"), "{error:?}");

        assert_eq!(
            agent.prompt_params(),
            prompt_before,
            "no further prompt is sent"
        );
        assert_eq!(
            std::fs::read_to_string(&transcript_path).unwrap(),
            transcript_before,
            "the refused follow-up writes no transcript entry"
        );
        assert!(
            matches!(next_event(&mut events).await, TuiEvent::Tick),
            "the refused follow-up emits no turn-started event"
        );
        assert_eq!(
            repo.get_task(task_id).unwrap().status,
            Status::Done,
            "the task stays done"
        );
        assert!(sessions.contains(&session));
        sessions.close(&session).await.unwrap();
        assert!(agent.finished().await);
    }
}
