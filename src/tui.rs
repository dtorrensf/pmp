// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context;
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use crossterm::{ExecutableCommand, cursor};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use signal_hook::consts::signal::{SIGINT, SIGTERM};
use signal_hook::flag;

pub mod assistant;
pub mod events;
pub mod sessions;
pub mod transcript;

use crate::app::App;
use crate::app::agents::AgentRequest;
use crate::app::assistant::AssistantRequest;
use crate::application::runs::PreparedResume;
use crate::config::{AppearanceConfig, Config};
use crate::editor;
use crate::screens::components::agent;
use crate::screens::components::glyphs::Glyphs;
use crate::screens::components::help;
use crate::screens::components::popup::{centered_rect, render_popup_scaffold};
use crate::screens::components::theme::Theme;
use crate::screens::components::toast;
use crate::screens::components::top_bar;
use crate::screens::keybinding_footer::render_footer;
use crate::screens::{Action, UiContext};
use crate::update::update_command;

use self::events::{EventSource, TuiEvent, TuiEvents};
use self::sessions::AgentSessions;

/// How long the loop waits for an event before producing an animation tick.
/// It also paces auto-refresh: see [`auto_refresh_ticks`].
const EVENT_TIMEOUT: Duration = Duration::from_millis(100);
/// Minimum time between screen refreshes triggered by agent activity. The agent
/// writes PMP data through MCP in another process, so the TUI re-reads the
/// store while the turn runs instead of duplicating those writes.
const AGENT_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
/// xterm-style escape codes that save and restore the window title. Terminals
/// that do not support them ignore the sequences.
const PUSH_TITLE: &[u8] = b"\x1b[22;0t";
const POP_TITLE: &[u8] = b"\x1b[23;0t";
/// Whether the title was pushed and still needs restoring. Guards against a
/// second restore (panic hook followed by `Drop`) popping an outer title.
static TITLE_PUSHED: AtomicBool = AtomicBool::new(false);

struct CancelUpdateCheckOnDrop(Option<Arc<AtomicBool>>);

impl Drop for CancelUpdateCheckOnDrop {
    fn drop(&mut self) {
        if let Some(cancel) = &self.0 {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// Number of consecutive event-loop timeouts that make up an auto-refresh interval.
fn auto_refresh_ticks(interval: Duration) -> usize {
    interval.as_millis().div_ceil(EVENT_TIMEOUT.as_millis()) as usize
}

/// Restores the terminal state that the TUI changes. Errors are deliberately
/// ignored: this also runs from `Drop` and from the panic hook, where there is
/// nowhere useful to report them.
fn restore_terminal() {
    let mut stdout = io::stdout();
    restore_terminal_on(&mut stdout);
}

fn restore_terminal_on(out: &mut impl Write) {
    let _ = disable_raw_mode();
    let _ = out.execute(LeaveAlternateScreen);
    if TITLE_PUSHED.swap(false, Ordering::Relaxed) {
        let _ = out.write_all(POP_TITLE);
    }
    let _ = out.execute(cursor::Show);
}

/// Restores the normal terminal before running an external editor. Errors are
/// returned so the loop can report them, and the terminal is best-effort
/// restored to a usable state on failure.
fn suspend_terminal() -> anyhow::Result<()> {
    let result = (|| -> anyhow::Result<()> {
        disable_raw_mode().context("disable raw mode")?;
        let mut stdout = io::stdout();
        stdout
            .execute(LeaveAlternateScreen)
            .context("leave alternate screen")?;
        if TITLE_PUSHED.swap(false, Ordering::Relaxed) {
            stdout
                .write_all(POP_TITLE)
                .context("restore window title")?;
        }
        stdout.execute(cursor::Show).context("show cursor")?;
        stdout.flush().context("flush terminal")?;
        Ok(())
    })();
    if result.is_err() {
        restore_terminal();
    }
    result
}

/// Re-enters the TUI terminal after the external editor exits. A failure is
/// cleaned up best-effort so the caller can abort and drop the terminal guard
/// without leaving a corrupted terminal behind.
fn resume_terminal() -> anyhow::Result<()> {
    let result = (|| -> anyhow::Result<()> {
        enable_raw_mode().context("enable raw mode")?;
        let mut stdout = io::stdout();
        stdout
            .execute(EnterAlternateScreen)
            .context("enter alternate screen")?;
        stdout.execute(cursor::Hide).context("hide cursor")?;
        stdout.write_all(PUSH_TITLE).context("save window title")?;
        stdout.flush().context("flush terminal")?;
        TITLE_PUSHED.store(true, Ordering::Relaxed);
        Ok(())
    })();
    if result.is_err() {
        restore_terminal();
    }
    result
}

/// Installs the terminal changes on construction and undoes them on drop, so a
/// panic or an early error can never leave the user in raw mode with an
/// alternate screen and a hidden cursor.
struct TerminalGuard;

impl TerminalGuard {
    fn install() -> anyhow::Result<Self> {
        enable_raw_mode().context("enable raw mode")?;
        let mut stdout = io::stdout();
        stdout
            .execute(EnterAlternateScreen)
            .context("enter alternate screen")?;
        stdout.execute(cursor::Hide).context("hide cursor")?;
        stdout.write_all(PUSH_TITLE).context("save window title")?;
        TITLE_PUSHED.store(true, Ordering::Relaxed);
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

/// Restores the terminal before delegating to the previously installed hook,
/// so a panic still prints its message on a usable terminal.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore_terminal();
        previous(info);
    }));
}

pub async fn run(mut app: App, config: &Config) -> anyhow::Result<()> {
    let appearance = &config.appearance;
    // The resolved profiles are part of the composition root; screens and the
    // loop never read the environment or the configuration file themselves.
    app.set_agent_profiles(config.agents.clone());
    app.set_editor_config(config.editor.clone());
    app.set_agent_idle_timeout(config.agent.idle_timeout);
    let _cancel_update_check = CancelUpdateCheckOnDrop(app.update_check_cancel_handle());
    install_panic_hook();
    let _terminal_guard = TerminalGuard::install()?;

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).context("create terminal")?;
    let terminate = setup_signal_flag().context("setup signal flag")?;
    // Every source —keys, ticks, the update check and the agent sessions—
    // arrives through this one stream.
    let mut events = TuiEvents::start(app.pending_update_slot(), EVENT_TIMEOUT)
        .context("start the event loop")?;
    let mut sessions = AgentSessions::new(events.sender());
    if let Some(runs_dir) = app.runs_dir() {
        sessions = sessions.with_runs_dir(runs_dir);
    }
    if let Some(worktrees_dir) = app.worktrees_dir() {
        sessions = sessions.with_worktrees_dir(worktrees_dir);
    }
    if let Some(data_dir) = app.data_dir() {
        sessions = sessions.with_mcp_data_dir(data_dir.to_path_buf());
    }
    // Composition root: the resolved configuration becomes the UI context
    // once, before the first frame.
    let ui = ui_context(appearance);

    run_loop(
        &mut app,
        &mut terminal,
        &mut events,
        &terminate,
        &ui,
        &mut sessions,
    )
    .await
}

/// Builds the UI context from the resolved appearance settings. This is the
/// only place where a palette, a token override and a glyph/motion switch
/// become the values a render sees.
fn ui_context(appearance: &AppearanceConfig) -> UiContext {
    let theme = Theme::from_parts(
        appearance.palette.as_deref(),
        &appearance.tokens,
        appearance.colors_enabled,
    );
    let glyphs = if appearance.ascii {
        Glyphs::ascii()
    } else {
        Glyphs::unicode()
    };
    UiContext::new(theme, glyphs, appearance.reduced_motion)
}

fn setup_signal_flag() -> anyhow::Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    flag::register(SIGTERM, stop.clone())?;
    flag::register(SIGINT, stop.clone())?;
    Ok(stop)
}

/// Measures the time since the event loop started and builds the context of
/// each frame from it.
///
/// There is no global state to withdraw on exit: the base context resolved by
/// the composition root has no frame time, so renders made after the loop (or
/// before it) stay static. Dropping the clock simply stops producing animated
/// frames.
struct FrameClock {
    started: std::time::Instant,
}

impl FrameClock {
    fn start() -> Self {
        Self {
            started: std::time::Instant::now(),
        }
    }

    /// The context of the frame being drawn: `base` with the elapsed time
    /// since the loop started.
    fn frame(&self, base: &UiContext) -> UiContext {
        base.with_frame_time(self.started.elapsed())
    }
}

/// Runs the loop and, whatever made it stop, cancels every agent session
/// before returning. This is the one place that guarantees the interface never
/// leaves an agent running.
async fn run_loop<B, E>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    events: &mut E,
    stop: &AtomicBool,
    ui: &UiContext,
    sessions: &mut AgentSessions,
) -> anyhow::Result<()>
where
    B: Backend,
    B::Error: Send + Sync + 'static,
    E: EventSource,
{
    let result = drive(app, terminal, events, stop, ui, sessions).await;
    sessions.cancel_all().await;
    result
}

/// The loop itself: draw the frame, then react to exactly one event.
async fn drive<B, E>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    events: &mut E,
    stop: &AtomicBool,
    ui: &UiContext,
    sessions: &mut AgentSessions,
) -> anyhow::Result<()>
where
    B: Backend,
    B::Error: Send + Sync + 'static,
    E: EventSource,
{
    let mut refresh_tick = 0usize;
    let mut last_agent_refresh = Instant::now();
    let mut shown_title = String::new();
    let frame_clock = FrameClock::start();

    while !stop.load(Ordering::Relaxed) {
        let frame_ui = frame_clock.frame(ui);
        app.tick();
        app.active_component().tick(&frame_ui);
        let title = top_bar::window_title(&app.breadcrumb());
        if title != shown_title {
            events.set_title(&title);
            shown_title = title;
        }
        terminal.draw(|frame| render_app_frame(app, frame, &frame_ui))?;

        match events.next_event().await? {
            TuiEvent::Input(event) => {
                if matches!(handle_input(app, event), Flow::Quit) {
                    return Ok(());
                }
            }
            TuiEvent::Tick => {
                if let Some(interval) = app.active_component().auto_refresh_interval() {
                    refresh_tick += 1;
                    if refresh_tick >= auto_refresh_ticks(interval) {
                        app.dispatch(Action::Refresh);
                        refresh_tick = 0;
                    }
                } else {
                    refresh_tick = 0;
                }
            }
            TuiEvent::Update(version) => app.set_update_available(version),
            TuiEvent::Agent(event) => {
                app.record_agent_event(*event);
                // The agent writes PMP data through its injected MCP server
                // from another process. Re-read the store while it works so
                // notes, statuses and dependencies appear without waiting for
                // the screen's full auto-refresh interval.
                if app.agent_run().is_some()
                    && last_agent_refresh.elapsed() >= AGENT_REFRESH_INTERVAL
                    && app.active_component().auto_refresh_interval().is_some()
                {
                    app.dispatch(Action::Refresh);
                    last_agent_refresh = Instant::now();
                }
            }
            TuiEvent::Permission(ask) => app.record_permission_ask(*ask),
            TuiEvent::Assistant(event) => app.record_assistant_event(*event),
            TuiEvent::AgentTurnStarted(started) => app.agent_turn_started(&started),
            TuiEvent::AgentFinished(finished) => {
                // A failed turn ends the session: finish its single run here,
                // before the panel reloads its history.
                if finished.session_closed {
                    sessions.close(&finished.session).await;
                }
                app.finish_agent_turn(&finished);
                if app.active_component().auto_refresh_interval().is_some() {
                    app.dispatch(Action::Refresh);
                }
            }
        }
        if let Some(directory) = app.take_editor_request() {
            open_in_editor(app, terminal, events, &directory).await?;
        }
        if let Some(session) = app.take_cancel_request()
            && let Err(error) = sessions.cancel(&session).await
        {
            app.agent_cancel_failed(error.user_message());
        }
        if let Some((session, text)) = app.take_follow_up()
            && let Err(error) = sessions.send_follow_up(&session, text)
        {
            if sessions.awaiting_reopen(&session) {
                app.agent_follow_up_rejected(error.user_message());
            } else {
                app.agent_follow_up_failed(error.user_message());
            }
        }
        if let Some(session) = app.take_session_close() {
            match sessions.close(&session).await {
                Some(closed) => app.agent_session_closed(&closed),
                None => app.agent_session_missing(&session),
            }
        }
        if let Some((session, value)) = app.take_model_choice() {
            if sessions.contains_assistant(&session) {
                match sessions
                    .apply_assistant_model(&session, value.as_deref())
                    .await
                {
                    Ok(model) => {
                        if let Err(error) = sessions.begin_assistant_prompt(&session) {
                            sessions.close_assistant(&session).await;
                            app.assistant_model_failed(error.user_message());
                        } else {
                            app.assistant_model_selected(&session, model);
                        }
                    }
                    Err(error) => {
                        sessions.close_assistant(&session).await;
                        app.assistant_model_failed(error.user_message());
                    }
                }
            } else {
                match sessions.apply_model(&session, value.as_deref()).await {
                    Ok(model) => {
                        if let Err(error) = sessions.begin_prompt(&session) {
                            sessions.close(&session).await;
                            app.agent_model_failed(error.user_message());
                        } else {
                            app.agent_model_selected(&session, model);
                        }
                    }
                    Err(error) => {
                        sessions.close(&session).await;
                        app.agent_model_failed(error.user_message());
                    }
                }
            }
        }
        if let Some(request) = app.take_agent_request() {
            start_agent_run(app, sessions, request).await;
        }
        if let Some(prepared) = app.take_agent_resume() {
            resume_agent_run(app, sessions, prepared).await;
        }
        if let Some((session, text)) = app.take_assistant_follow_up()
            && let Err(error) = sessions.send_assistant_follow_up(&session, text)
        {
            app.assistant_follow_up_failed(error.user_message());
        }
        if let Some(session) = app.take_assistant_close() {
            sessions.close_assistant(&session).await;
            app.assistant_closed(&session);
        }
        if let Some(request) = app.take_assistant_request() {
            start_form_assistant(app, sessions, request).await;
        }
    }
    Ok(())
}

/// Suspends the TUI terminal, runs the external editor and waits for it, then
/// re-enters the TUI and forces a full redraw. Terminal state is restored even
/// when the editor cannot start or exits with an error.
async fn open_in_editor<B, E>(
    app: &mut App,
    terminal: &mut Terminal<B>,
    events: &mut E,
    directory: &std::path::Path,
) -> anyhow::Result<()>
where
    B: Backend,
    B::Error: Send + Sync + 'static,
    E: EventSource,
{
    let editor_config = app.editor_config().clone();
    let mut failure = None;
    match events.suspend_terminal() {
        Ok(()) => {
            if let Err(error) = editor::open_directory(&editor_config, directory) {
                failure = Some(error.to_string());
            }
        }
        Err(error) => {
            failure = Some(format!(
                "Cannot suspend the terminal to open the editor: {error}"
            ));
        }
    }
    if let Err(error) = events.resume_terminal() {
        return Err(error).context("resume the terminal after the external editor");
    }
    if let Some(message) = failure {
        app.editor_failed(message);
    }
    terminal
        .clear()
        .context("redraw the terminal after the external editor")?;
    Ok(())
}

/// Launches the form assistant. It has no worktree, no run row and no MCP
/// server; a failure only closes the modal with an error toast.
async fn start_form_assistant(
    app: &mut App,
    sessions: &mut AgentSessions,
    request: AssistantRequest,
) {
    let Some(profile) = app.agent_profile(&request.agent).cloned() else {
        app.assistant_start_failed(format!(
            "agent profile '{}' is not configured",
            request.agent
        ));
        return;
    };
    match sessions
        .start_assistant(
            &request.agent,
            &profile,
            &request.prepared.cwd,
            request.prepared.prompt,
        )
        .await
    {
        Ok(started) => {
            app.assistant_session_started(&started);
            if let Some(picker) = started.model_picker {
                app.request_assistant_model_choice(started.session, picker);
            }
        }
        Err(error) => app.assistant_start_failed(error.user_message()),
    }
}

/// Launches the validated run. A failure leaves the task untouched and becomes
/// an error toast; the loop keeps running.
async fn start_agent_run(app: &mut App, sessions: &mut AgentSessions, request: AgentRequest) {
    let Some(profile) = app.agent_profile(&request.agent).cloned() else {
        app.agent_start_failed(format!(
            "agent profile '{}' is not configured",
            request.agent
        ));
        return;
    };
    let repo = app.repo.clone();
    match sessions
        .start_task(&request.agent, &profile, &request.prepared, repo)
        .await
    {
        Ok(started) => {
            app.agent_session_started(started.session.clone(), started.model.clone());
            app.push_success(format!(
                "Agent works in branch {} at {}",
                started.workspace.branch, started.workspace.path
            ));
            if let Some(picker) = started.model_picker {
                app.request_model_choice(started.session, picker);
            }
            // Show the task's new in-progress state without waiting for the
            // dashboard's periodic refresh.
            app.dispatch(Action::Refresh);
        }
        Err(error) => app.agent_start_failed(error.user_message()),
    }
}

/// Reopens a closed run over its retained worktree. A failure leaves the
/// history view and the persisted row, worktree and transcript untouched and
/// becomes an error toast.
async fn resume_agent_run(app: &mut App, sessions: &mut AgentSessions, prepared: PreparedResume) {
    let repo = app.repo.clone();
    match sessions.resume_task(&prepared, repo).await {
        Ok(resumed) => {
            app.agent_session_resumed(&prepared, &resumed);
            // Show the restored task state without waiting for the dashboard's
            // periodic refresh.
            app.dispatch(Action::Refresh);
        }
        Err(error) => app.agent_resume_failed(error.user_message()),
    }
}

/// What a handled input asks the loop to do next.
enum Flow {
    Continue,
    Quit,
}

/// Routes one terminal event: global shortcuts first, then the active screen.
fn handle_input(app: &mut App, event: Event) -> Flow {
    // Resize, paste, focus and mouse events are redrawn but not routed.
    let Event::Key(key) = event else {
        return Flow::Continue;
    };
    if key.kind != KeyEventKind::Press {
        return Flow::Continue;
    }
    if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
        return Flow::Quit;
    }
    if app.handle_agent_key(key.code, key.modifiers)
        || app.handle_assistant_key(key.code, key.modifiers)
        || app.handle_update_key(key.code, key.modifiers)
        || app.handle_help_key(key.code, key.modifiers)
        || app.handle_toast_key(key.code)
    {
        return Flow::Continue;
    }
    let mut next = app.active_component().handle_event(&Event::Key(key));
    while let Some(action) = next {
        if matches!(action, Action::Quit) {
            return Flow::Quit;
        }
        next = app.dispatch(action);
    }
    Flow::Continue
}

/// Shared drawing for the whole application frame: active screen, footer
/// (with the update hint when available), update banner and error overlay.
fn render_app_frame(app: &mut App, frame: &mut Frame, ui: &UiContext) {
    let area = frame.area();
    let status_height = if app.agent_status().is_some() {
        agent::STATUS_HEIGHT
    } else {
        0
    };
    // The agent detail is a full screen: it takes the body and its own footer
    // row, so no global shortcut footer is drawn below it.
    let panel_open = app.is_agent_panel_open();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints(if panel_open {
            vec![
                Constraint::Length(1),
                Constraint::Min(0),
                Constraint::Length(status_height),
            ]
        } else {
            vec![
                Constraint::Length(1),
                Constraint::Min(0),
                Constraint::Length(status_height),
                Constraint::Length(1),
            ]
        })
        .split(area);
    let (top, body, status) = (chunks[0], chunks[1], chunks[2]);
    top_bar::render(
        frame,
        top,
        &app.breadcrumb(),
        app.current_version(),
        app.update_version(),
        ui,
    );
    if panel_open {
        if let Some(panel) = app.agent_panel_view() {
            agent::render_panel(frame, body, &panel, ui);
        }
    } else {
        let keys = app.active_component().keybindings();
        app.active_component().render(frame, body, ui);
        let help_hint = !app.screen.accepts_text_input();
        render_footer(frame, chunks[3], keys, help_hint, ui);
    }
    if status_height > 0
        && let Some(agent_status) = app.agent_status()
    {
        agent::render_status(frame, status, &agent_status, ui);
    }
    if let Some(text) = app.agent_confirmation() {
        agent::render_confirmation(frame, area, text, ui);
    }
    if let Some((agents, selected)) = app.agent_picker() {
        agent::render_picker(frame, area, agents, selected, ui);
    }
    if let Some(assistant) = app.assistant_view() {
        crate::screens::components::assistant::render(frame, area, &assistant, ui);
    }
    if let Some(picker) = app.model_picker() {
        agent::render_model_picker(
            frame,
            area,
            &picker.agent,
            picker.task_id,
            &picker.choices,
            picker.selected,
            ui,
        );
    }
    if let Some(dialog) = app.permission_dialog() {
        agent::render_permission(frame, area, &dialog, ui);
    }
    if let (true, Some(version)) = (app.is_update_banner_open(), app.update_version()) {
        render_update_banner(frame, version, app.current_version(), area, ui);
    }
    if app.is_help_open() {
        let sections = app.active_component().help_sections();
        help::render_overlay(frame, area, &sections, ui);
    }
    if let Some(toast) = app.toasts().current() {
        let queued = app.toasts().len();
        let age = app.toast_age().unwrap_or_default();
        toast::render(frame, toast, queued, body, age, ui);
    }
}

fn render_update_banner(
    frame: &mut Frame,
    version: &str,
    current_version: &str,
    area: Rect,
    ui: &UiContext,
) {
    let popup = centered_rect(64, 9, area);
    let inner = render_popup_scaffold(frame, popup, "Update available", ui);
    let command = update_command(version);
    let text = format!(
        "New version: v{version} (current: v{current_version})\n\nUpdate with:\n{command}\n\nEsc: close"
    );
    frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: true }), inner);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use crate::db::repository::RepositoryPolicy;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::acp::sim::{self, SimOptions};
    use crate::config::{AgentProfile, EditorConfig};
    use crate::db::repository::{NoteRepository, ProjectRepository, RunRepository, TaskRepository};
    use crate::db::stub::StubRepository;
    use crate::domain::agent_run::AgentRunStatus;
    use crate::domain::task::{Priority, Status};
    use crate::screens::AUTO_REFRESH_INTERVAL;
    use crate::screens::{Action, Screen};

    use super::*;

    #[test]
    fn ui_context_reflects_the_resolved_appearance() {
        use std::collections::BTreeMap;

        use ratatui::style::Color;

        let appearance = AppearanceConfig {
            palette: Some("bright".to_string()),
            colors_enabled: false,
            tokens: BTreeMap::from([("accent".to_string(), "red".to_string())]),
            ascii: true,
            reduced_motion: true,
        };

        let ui = ui_context(&appearance);

        assert!(!ui.theme().colors_enabled);
        assert_eq!(ui.theme().accent, Color::Red);
        assert_eq!(ui.glyphs(), Glyphs::ascii());
        assert!(ui.motion().is_reduced());
    }

    #[tokio::test]
    async fn restore_terminal_leaves_alternate_screen_and_shows_cursor() {
        let mut out = Vec::new();
        restore_terminal_on(&mut out);
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("\x1b[?1049l"),
            "missing LeaveAlternateScreen: {text:?}"
        );
        assert!(text.contains("\x1b[?25h"), "missing Show cursor: {text:?}");
    }

    fn key_event(code: KeyCode) -> Event {
        Event::Key(KeyEvent {
            code,
            modifiers: KeyModifiers::empty(),
            kind: KeyEventKind::Press,
            state: KeyEventState::empty(),
        })
    }

    fn ctrl_c_event() -> Event {
        Event::Key(KeyEvent {
            code: KeyCode::Char('c'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::empty(),
        })
    }

    fn char_event(c: char) -> Event {
        key_event(KeyCode::Char(c))
    }

    /// Test event source that replays a scripted sequence of [`TuiEvent`]s.
    /// Running out of script means "the loop has nothing left to react to": it
    /// stops, exactly like a real timeout followed by a stop request.
    struct VecEventSource {
        events: Vec<TuiEvent>,
        index: usize,
        stop: Option<Arc<AtomicBool>>,
    }

    impl VecEventSource {
        fn new(events: Vec<Event>) -> Self {
            Self {
                events: events.into_iter().map(TuiEvent::Input).collect(),
                index: 0,
                stop: None,
            }
        }

        fn with_stop(events: Vec<Event>, stop: Arc<AtomicBool>) -> Self {
            Self {
                events: events.into_iter().map(TuiEvent::Input).collect(),
                index: 0,
                stop: Some(stop),
            }
        }

        /// Replays events as they are, for the ones a terminal never produces.
        fn with_events(events: Vec<TuiEvent>, stop: Arc<AtomicBool>) -> Self {
            Self {
                events,
                index: 0,
                stop: Some(stop),
            }
        }

        /// `None` entries become animation ticks.
        fn with_timeouts(events: Vec<Option<Event>>, stop: Arc<AtomicBool>) -> Self {
            Self {
                events: events
                    .into_iter()
                    .map(|event| event.map_or(TuiEvent::Tick, TuiEvent::Input))
                    .collect(),
                index: 0,
                stop: Some(stop),
            }
        }
    }

    impl EventSource for VecEventSource {
        async fn next_event(&mut self) -> anyhow::Result<TuiEvent> {
            if self.index < self.events.len() {
                let event = self.events[self.index].clone();
                self.index += 1;
                return Ok(event);
            }
            if let Some(stop) = &self.stop {
                stop.store(true, Ordering::Relaxed);
            }
            Ok(TuiEvent::Tick)
        }
    }

    /// A registry with no sessions, which is all these loop tests need.
    fn test_sessions() -> AgentSessions {
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        AgentSessions::new(sender)
    }

    fn setup_app_with_project() -> (Arc<StubRepository>, App) {
        let repo = Arc::new(StubRepository::default());
        let project = repo.create_project("Alpha", "First project", None).unwrap();
        let project_id = project.id.unwrap();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "Task 1",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "Task 2",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "Task 3",
            "",
            Status::Done,
            Priority::Low,
        )
        .unwrap();
        let mut app = App::new(repo.clone());
        app.dispatch(Action::Navigate(Screen::ProjectDashboard { project_id }));
        app.dispatch(Action::Navigate(Screen::ProjectList));
        (repo, app)
    }

    async fn run_with_events(app: &mut App, events: Vec<Event>) -> anyhow::Result<()> {
        let stop = Arc::new(AtomicBool::new(false));
        let mut events = VecEventSource::with_stop(events, stop.clone());
        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend)?;
        run_loop(
            app,
            &mut terminal,
            &mut events,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
    }

    #[tokio::test]
    async fn run_loop_breaks_on_quit_action() {
        let (_repo, mut app) = setup_app_with_project();
        let events = vec![char_event('q'), key_event(KeyCode::Enter)];

        let result = run_with_events(&mut app, events).await;

        assert!(result.is_ok());
        assert_eq!(app.screen, Screen::ProjectList);
    }

    #[test]
    fn error_toast_is_drawn_above_the_footer() {
        let (_repo, mut app) = setup_app_with_project();
        app.dispatch(Action::SaveProject {
            project_id: None,
            name: "   ".to_string(),
            description: String::new(),
            working_dir: String::new(),
        });

        let text = render_app_to_string_at_size(&mut app, 160, 24);
        let lines: Vec<&str> = text.lines().collect();
        let footer = lines.last().unwrap();
        let toast_row = lines
            .iter()
            .position(|line| line.contains("Project name cannot be empty"))
            .expect("toast message is drawn");

        assert!(lines[toast_row - 1].contains("Error"), "{text}");
        assert!(
            toast_row < lines.len() - 1,
            "toast must not cover the footer"
        );
        assert!(footer.contains("Quit"), "footer stays visible: {footer:?}");
    }

    #[tokio::test]
    async fn question_mark_opens_help_and_swallows_keys_until_closed() {
        let (_repo, mut app) = setup_app_with_project();
        // `q` would quit, but while the overlay is open it must be swallowed.
        let events = vec![char_event('?'), char_event('q')];

        run_with_events(&mut app, events).await.unwrap();

        assert!(app.is_help_open());
        assert_eq!(app.screen, Screen::ProjectList);
    }

    #[tokio::test]
    async fn esc_closes_help_without_reaching_the_screen() {
        let (_repo, mut app) = setup_app_with_project();
        let events = vec![char_event('?'), key_event(KeyCode::Esc), char_event('q')];

        let result = run_with_events(&mut app, events).await;

        // The final `q` quits, proving the overlay closed on Esc.
        assert!(result.is_ok());
        assert!(!app.is_help_open());
    }

    #[tokio::test]
    async fn help_overlay_lists_the_active_screen_sections() {
        let (_repo, mut app) = setup_app_with_project();
        run_with_events(&mut app, vec![char_event('?')])
            .await
            .unwrap();

        let text = render_app_to_string(&mut app);

        assert!(text.contains("Shortcuts"), "{text}");
        assert!(text.contains("Navigation"), "{text}");
        assert!(text.contains("Projects"), "{text}");
    }

    #[test]
    fn tui_cleanup_cancels_background_update_check() {
        let cancel = Arc::new(AtomicBool::new(false));

        drop(CancelUpdateCheckOnDrop(Some(cancel.clone())));

        assert!(cancel.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn event_loop_navigates_entry_to_dashboard_on_enter() {
        let (_repo, mut app) = setup_app_with_project();
        assert_eq!(app.screen, Screen::ProjectList);

        run_with_events(&mut app, vec![key_event(KeyCode::Enter)])
            .await
            .unwrap();

        assert!(matches!(app.screen, Screen::ProjectDashboard { .. }));
    }

    #[tokio::test]
    async fn event_loop_ctrl_c_exits() {
        let (_repo, mut app) = setup_app_with_project();
        let result = run_with_events(&mut app, vec![ctrl_c_event()]).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn the_loop_applies_the_version_the_background_check_found() {
        let (_repo, mut app) = setup_app_with_project();
        assert!(!app.has_update());
        let stop = Arc::new(AtomicBool::new(false));
        let mut source =
            VecEventSource::with_events(vec![TuiEvent::Update("0.9.0".to_string())], stop.clone());
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();

        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();

        assert_eq!(app.update_version(), Some("0.9.0"));
    }

    #[tokio::test]
    async fn the_loop_records_the_progress_of_an_agent_session() {
        let (_repo, mut app) = setup_app_with_project();
        let session = crate::acp::SessionId::new("sess-1");
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = VecEventSource::with_events(
            vec![TuiEvent::Agent(Box::new(events::AgentEvent {
                session: session.clone(),
                agent: "claude".to_string(),
                event: crate::acp::AcpEvent::Update(crate::acp::SessionUpdateNotification {
                    session_id: session.clone(),
                    update: crate::acp::SessionUpdate::AgentMessageChunk {
                        content: crate::acp::ContentBlock::text("almost there"),
                        message_id: None,
                    },
                }),
            }))],
            stop.clone(),
        );
        let mut terminal = Terminal::new(TestBackend::new(60, 24)).unwrap();

        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();

        let activity = app.agent_activity().get(&session).expect("the session");
        assert_eq!(activity.agent, "claude");
        assert!(
            activity.output.contains("almost there"),
            "{}",
            activity.output
        );
        assert!(activity.usage.is_none());
    }

    #[tokio::test]
    async fn dashboard_auto_refreshes_after_timeouts() {
        let (repo, mut app) = setup_app_with_project();
        app.dispatch(Action::Navigate(Screen::VersionDashboard {
            project_id: 1,
            version_id: app.repo.default_version_id(1).unwrap(),
        }));

        repo.create_task(
            1,
            repo.default_version_id(1).unwrap(),
            "Auto",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();

        let events: Vec<Option<Event>> =
            std::iter::repeat_n(None, auto_refresh_ticks(AUTO_REFRESH_INTERVAL))
                .chain(std::iter::once(Some(char_event('q'))))
                .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = VecEventSource::with_timeouts(events, stop.clone());
        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();

        let text = render_app_to_string(&mut app);
        assert!(
            text.contains("Auto"),
            "dashboard should auto-refresh and show the new task"
        );
    }

    #[tokio::test]
    async fn agent_activity_refreshes_the_dashboard_from_the_shared_store() {
        let (repo, mut app, _workspace, task_id) = agent_app();
        app.dispatch(Action::ImplementTask { task_id });
        let _request = app.take_agent_request().expect("the run is queued");
        let session = crate::acp::SessionId::new("sess-refresh");
        app.agent_session_started(session.clone(), None);
        // The run opened the panel; close it so `q` reaches the screen and the
        // scripted channel can stop the loop.
        assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));

        // Another process (the injected MCP server) writes through SQLite.
        repo.create_task(
            1,
            repo.default_version_id(1).unwrap(),
            "MCP live task",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();

        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = ChannelSource {
            receiver,
            sender: sender.clone(),
            stop: stop.clone(),
            cancel_on_first_update: false,
        };
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(600)).await;
            let _ = sender.send(TuiEvent::Agent(Box::new(events::AgentEvent {
                session,
                agent: "sim".to_string(),
                event: crate::acp::AcpEvent::Update(crate::acp::SessionUpdateNotification {
                    session_id: crate::acp::SessionId::new("sess-refresh"),
                    update: crate::acp::SessionUpdate::AgentMessageChunk {
                        content: crate::acp::ContentBlock::text("MCP wrote a note"),
                        message_id: None,
                    },
                }),
            })));
            let _ = sender.send(TuiEvent::Input(char_event('q')));
        });

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();

        let text = render_app_to_string_at_size(&mut app, 100, 30);
        assert!(
            text.contains("MCP live task"),
            "an agent write through MCP is visible without waiting for the auto-refresh: {text}"
        );
    }

    #[tokio::test]
    async fn dashboard_auto_refresh_pauses_while_task_list_dialog_is_open() {
        let (repo, mut app) = setup_app_with_project();
        app.dispatch(Action::Navigate(Screen::VersionDashboard {
            project_id: 1,
            version_id: app.repo.default_version_id(1).unwrap(),
        }));
        repo.create_task(
            1,
            repo.default_version_id(1).unwrap(),
            "Dialog task",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();

        let open_filter_events: Vec<Option<Event>> = std::iter::once(Some(char_event('f')))
            .chain(std::iter::repeat_n(
                None,
                auto_refresh_ticks(AUTO_REFRESH_INTERVAL),
            ))
            .chain(std::iter::once(Some(char_event('q'))))
            .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = VecEventSource::with_timeouts(open_filter_events, stop.clone());
        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();

        let text = render_app_to_string(&mut app);
        assert!(text.contains("Filter"));
        assert!(!text.contains("Dialog task"));

        let close_filter_events: Vec<Option<Event>> =
            std::iter::once(Some(key_event(KeyCode::Esc)))
                .chain(std::iter::repeat_n(
                    None,
                    auto_refresh_ticks(AUTO_REFRESH_INTERVAL),
                ))
                .chain(std::iter::once(Some(char_event('q'))))
                .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = VecEventSource::with_timeouts(close_filter_events, stop.clone());
        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();

        assert!(render_app_to_string(&mut app).contains("Dialog task"));
    }

    #[tokio::test]
    async fn project_list_auto_refreshes_progress_after_timeouts() {
        let (repo, mut app) = setup_app_with_project();
        assert_eq!(app.screen, Screen::ProjectList);

        let task_id = repo
            .list_tasks_by_project(1)
            .unwrap()
            .into_iter()
            .find(|task| task.status == Status::Todo)
            .unwrap()
            .id
            .unwrap();
        repo.update_task_status(task_id, Status::Done).unwrap();

        let events: Vec<Option<Event>> =
            std::iter::repeat_n(None, auto_refresh_ticks(AUTO_REFRESH_INTERVAL))
                .chain(std::iter::once(Some(char_event('q'))))
                .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = VecEventSource::with_timeouts(events, stop.clone());
        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();

        let text = render_app_to_string(&mut app);
        assert!(
            text.contains("67%") && text.contains("· 1 version"),
            "project progress should be refreshed"
        );
    }

    /// Event source that records every window title the loop asks for.
    struct TitleRecorder {
        titles: Vec<String>,
        remaining: usize,
        stop: Arc<AtomicBool>,
    }

    impl EventSource for TitleRecorder {
        async fn next_event(&mut self) -> anyhow::Result<TuiEvent> {
            if self.remaining == 0 {
                self.stop.store(true, Ordering::Relaxed);
            }
            self.remaining = self.remaining.saturating_sub(1);
            Ok(TuiEvent::Tick)
        }

        fn set_title(&mut self, title: &str) {
            self.titles.push(title.to_string());
        }
    }

    #[tokio::test]
    async fn window_title_is_set_for_the_current_context_only_when_it_changes() {
        let (_repo, mut app) = setup_app_with_project();
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = TitleRecorder {
            titles: Vec::new(),
            remaining: 3,
            stop: stop.clone(),
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();
        assert_eq!(source.titles, vec!["pmp — Projects".to_string()]);

        app.dispatch(Action::Navigate(Screen::ProjectDashboard { project_id: 1 }));
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = TitleRecorder {
            titles: Vec::new(),
            remaining: 2,
            stop: stop.clone(),
        };
        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();
        assert_eq!(source.titles, vec!["pmp — Alpha".to_string()]);
    }

    #[test]
    fn top_bar_shows_breadcrumb_on_the_first_row() {
        let (_repo, mut app) = setup_app_with_project();
        app.dispatch(Action::Navigate(Screen::ProjectDashboard { project_id: 1 }));
        let text = render_app_to_string_at_size(&mut app, 120, 24);
        let first = text.lines().next().unwrap();
        assert!(first.contains("PMP v"), "{first:?}");
        assert!(first.contains("Alpha"), "{first:?}");
    }

    #[tokio::test]
    async fn sigterm_flag_breaks_loop() {
        let (_repo, mut app) = setup_app_with_project();
        let stop = Arc::new(AtomicBool::new(true));
        let mut events = VecEventSource::new(vec![]);
        let backend = TestBackend::new(60, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        let result = run_loop(
            &mut app,
            &mut terminal,
            &mut events,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await;

        assert!(result.is_ok());
        assert_eq!(app.screen, Screen::ProjectList);
    }

    #[cfg(unix)]
    #[test]
    fn sigterm_signal_sets_stop_flag() {
        let stop = setup_signal_flag().unwrap();
        assert!(!stop.load(Ordering::Relaxed));

        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            signal_hook::low_level::raise(SIGTERM).unwrap();
        });

        let start = std::time::Instant::now();
        while !stop.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(stop.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn full_navigation_entry_to_dashboard_to_form_and_back() {
        let (_repo, mut app) = setup_app_with_project();
        let events = vec![
            key_event(KeyCode::Enter),
            char_event('t'),
            key_event(KeyCode::Esc),
            key_event(KeyCode::Esc),
        ];

        run_with_events(&mut app, events).await.unwrap();

        assert_eq!(app.screen, Screen::ProjectList);
    }

    #[test]
    fn entry_screen_snapshot() {
        let (_repo, mut app) = setup_app_with_project();
        insta::assert_snapshot!(render_app_to_string(&mut app));
    }

    #[test]
    fn dashboard_screen_snapshot() {
        let (_repo, mut app) = setup_app_with_project();
        app.dispatch(Action::Navigate(Screen::ProjectDashboard { project_id: 1 }));
        insta::assert_snapshot!(render_app_to_string(&mut app));
    }

    #[test]
    fn task_form_screen_snapshot() {
        let (_repo, mut app) = setup_app_with_project();
        app.dispatch(Action::Navigate(Screen::ProjectDashboard { project_id: 1 }));
        app.dispatch(Action::Navigate(Screen::TaskForm {
            version_id: app.repo.default_version_id(1).unwrap(),
            task_id: None,
        }));
        insta::assert_snapshot!(render_app_to_string(&mut app));
    }

    #[test]
    fn entry_footer_shows_context_keys() {
        let (_repo, mut app) = setup_app_with_project();
        let text = render_app_to_string_at_size(&mut app, 160, 24);
        let last_line = text.lines().last().unwrap();
        assert!(last_line.contains("Enter: Open"));
        assert!(last_line.contains("c: Create"));
        assert!(last_line.contains("q: Quit"));
    }

    #[test]
    fn dashboard_footer_shows_context_keys() {
        let (_repo, mut app) = setup_app_with_project();
        app.dispatch(Action::Navigate(Screen::ProjectDashboard { project_id: 1 }));
        // Render wide enough to fit every context key; the footer truncates at
        // 80 columns, which would hide the trailing keys.
        let text = render_app_to_string_at_size(&mut app, 160, 24);
        let last_line = text.lines().last().unwrap();
        assert!(last_line.contains("Enter: Open"));
        assert!(last_line.contains("c: New Version"));
        assert!(last_line.contains("v: Edit Version"));
        assert!(last_line.contains("r: Cycle Status"));
        assert!(last_line.contains("d: Delete"));
    }

    #[test]
    fn task_form_footer_shows_context_keys() {
        let (_repo, mut app) = setup_app_with_project();
        app.dispatch(Action::Navigate(Screen::ProjectDashboard { project_id: 1 }));
        app.dispatch(Action::Navigate(Screen::TaskForm {
            version_id: app.repo.default_version_id(1).unwrap(),
            task_id: None,
        }));
        let text = render_app_to_string(&mut app);
        let last_line = text.lines().last().unwrap();
        assert!(last_line.contains("Ctrl+s: Submit"));
        assert!(last_line.contains("Esc: Cancel"));
    }

    #[test]
    fn layout_reserves_bottom_row_for_footer() {
        let (_repo, mut app) = setup_app_with_project();
        let text = render_app_to_string(&mut app);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 24);
        assert!(lines[0].contains("Projects"));
        assert!(lines.last().unwrap().contains("Enter: Open"));
        assert!(!lines[lines.len() - 2].contains("Enter: Open"));
    }

    /// Scripted event source that records the terminal suspend/resume calls
    /// made around an external editor.
    struct EditorEventSource {
        events: Vec<TuiEvent>,
        index: usize,
        suspend: Arc<std::sync::atomic::AtomicUsize>,
        resume: Arc<std::sync::atomic::AtomicUsize>,
        fail_suspend: bool,
    }

    impl EditorEventSource {
        fn new(events: Vec<Event>) -> Self {
            Self {
                events: events.into_iter().map(TuiEvent::Input).collect(),
                index: 0,
                suspend: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                resume: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                fail_suspend: false,
            }
        }
    }

    impl EventSource for EditorEventSource {
        async fn next_event(&mut self) -> anyhow::Result<TuiEvent> {
            if self.index < self.events.len() {
                let event = self.events[self.index].clone();
                self.index += 1;
                return Ok(event);
            }
            Ok(TuiEvent::Tick)
        }

        fn suspend_terminal(&mut self) -> anyhow::Result<()> {
            self.suspend.fetch_add(1, Ordering::SeqCst);
            if self.fail_suspend {
                anyhow::bail!("the terminal cannot be suspended");
            }
            Ok(())
        }

        fn resume_terminal(&mut self) -> anyhow::Result<()> {
            self.resume.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn app_with_working_dir() -> (Arc<StubRepository>, App, tempfile::TempDir) {
        let repo = Arc::new(StubRepository::default());
        let dir = tempfile::tempdir().unwrap();
        repo.create_project("Alpha", "", Some(dir.path().to_str().unwrap()))
            .unwrap();
        let mut app = App::new(repo.clone());
        app.set_editor_config(EditorConfig {
            command: Some("true".to_string()),
            args: Vec::new(),
        });
        (repo, app, dir)
    }

    #[tokio::test]
    async fn uppercase_e_suspends_runs_and_resumes_the_editor() {
        let (_repo, mut app, _dir) = app_with_working_dir();
        let mut source = EditorEventSource::new(vec![char_event('E'), char_event('q')]);
        let stop = Arc::new(AtomicBool::new(false));
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();

        assert_eq!(source.suspend.load(Ordering::SeqCst), 1);
        assert_eq!(source.resume.load(Ordering::SeqCst), 1);
        assert!(app.error().is_none(), "{:?}", app.error());
    }

    #[tokio::test]
    async fn editor_failure_still_resumes_the_terminal_and_reports_the_error() {
        let repo = Arc::new(StubRepository::default());
        let dir = tempfile::tempdir().unwrap();
        repo.create_project("Alpha", "", Some(dir.path().to_str().unwrap()))
            .unwrap();
        let mut app = App::new(repo);
        app.set_editor_config(EditorConfig {
            command: Some("pmp-editor-that-does-not-exist".to_string()),
            args: Vec::new(),
        });
        let mut source = EditorEventSource::new(vec![char_event('E'), char_event('q')]);
        let stop = Arc::new(AtomicBool::new(false));
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();

        assert_eq!(source.suspend.load(Ordering::SeqCst), 1);
        assert_eq!(source.resume.load(Ordering::SeqCst), 1);
        assert!(
            app.error()
                .unwrap()
                .to_lowercase()
                .contains("cannot launch editor"),
            "{:?}",
            app.error()
        );
    }

    #[tokio::test]
    async fn suspend_failure_does_not_spawn_the_editor_and_still_resumes() {
        let (_repo, mut app, _dir) = app_with_working_dir();
        let mut source = EditorEventSource::new(vec![char_event('E'), char_event('q')]);
        source.fail_suspend = true;
        let stop = Arc::new(AtomicBool::new(false));
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();

        run_loop(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut test_sessions(),
        )
        .await
        .unwrap();

        assert_eq!(source.suspend.load(Ordering::SeqCst), 1);
        assert_eq!(source.resume.load(Ordering::SeqCst), 1);
        assert!(
            app.error().unwrap().contains("Cannot suspend the terminal"),
            "{:?}",
            app.error()
        );
    }

    fn render_app_to_string(app: &mut App) -> String {
        render_app_to_string_at_size(app, 80, 24)
    }

    fn render_app_to_string_at_size(app: &mut App, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_app_frame(app, frame, &UiContext::default()))
            .unwrap();
        buffer_to_string(terminal.backend().buffer())
    }

    fn buffer_to_string(buffer: &ratatui::buffer::Buffer) -> String {
        let area = buffer.area();
        let mut lines = Vec::new();
        for y in area.y..area.y + area.height {
            let mut line = String::new();
            for x in area.x..area.x + area.width {
                line.push_str(buffer[(x, y)].symbol());
            }
            lines.push(line.trim_end().to_string());
        }
        lines.join("\n")
    }

    fn app_with_update(version: &str) -> (Arc<StubRepository>, App) {
        let (repo, mut app) = setup_app_with_project();
        app.set_update_available(version.to_string());
        (repo, app)
    }

    #[tokio::test]
    async fn u_opens_update_banner_and_esc_closes_it() {
        let (_repo, mut app) = app_with_update("0.4.0");

        run_with_events(&mut app, vec![char_event('u')])
            .await
            .unwrap();
        assert!(app.is_update_banner_open());
        assert!(render_app_to_string(&mut app).contains("Update available"));

        run_with_events(&mut app, vec![key_event(KeyCode::Esc)])
            .await
            .unwrap();
        assert!(!app.is_update_banner_open());
        assert!(!render_app_to_string(&mut app).contains("Update available"));
    }

    #[tokio::test]
    async fn u_does_nothing_without_update() {
        let (_repo, mut app) = setup_app_with_project();

        run_with_events(&mut app, vec![char_event('u')])
            .await
            .unwrap();

        assert!(!app.is_update_banner_open());
    }

    #[tokio::test]
    async fn u_is_text_input_inside_forms() {
        let (_repo, mut app) = app_with_update("0.4.0");
        app.dispatch(Action::Navigate(Screen::ProjectDashboard { project_id: 1 }));
        app.dispatch(Action::Navigate(Screen::TaskForm {
            version_id: app.repo.default_version_id(1).unwrap(),
            task_id: None,
        }));

        run_with_events(&mut app, vec![char_event('u')])
            .await
            .unwrap();

        assert!(!app.is_update_banner_open());
    }

    #[tokio::test]
    async fn open_update_banner_swallows_keys_except_esc() {
        let (_repo, mut app) = app_with_update("0.4.0");

        // Enter would open the dashboard if it reached the project list.
        run_with_events(&mut app, vec![char_event('u'), key_event(KeyCode::Enter)])
            .await
            .unwrap();

        assert!(app.is_update_banner_open());
        assert_eq!(app.screen, Screen::ProjectList);
    }

    #[test]
    fn update_hint_is_in_the_top_bar_not_the_footer() {
        let (_repo, mut app) = app_with_update("0.4.0");
        let text = render_app_to_string_at_size(&mut app, 120, 24);
        let first = text.lines().next().unwrap();
        let last_line = text.lines().last().unwrap();
        assert!(first.contains("⬆ New v0.4.0 (u)"), "{first:?}");
        assert!(!last_line.contains("(u)"), "{last_line:?}");
        assert!(last_line.contains("Enter: Open"));
    }

    #[test]
    fn footer_has_no_update_hint_without_update() {
        let (_repo, mut app) = setup_app_with_project();
        let text = render_app_to_string(&mut app);
        assert!(!text.lines().last().unwrap().contains("(u)"));
    }

    #[test]
    fn update_banner_snapshot() {
        let (_repo, mut app) = app_with_update("0.4.0");
        app.set_current_version("0.3.0");
        app.open_update_banner();
        insta::assert_snapshot!(render_app_to_string(&mut app));
    }

    #[test]
    fn frame_clock_animates_frames_and_leaves_the_base_context_still() {
        let base = UiContext::default();
        {
            let clock = FrameClock::start();
            let frame = clock.frame(&base);
            assert!(frame.frame_time().is_some());
            assert!(frame.animating());
        }
        // No global clock survives the loop: the base context stays static.
        assert_eq!(base.frame_time(), None);
        assert!(!base.animating());
    }

    /// Event source fed by a real channel, so the agent bridge and the loop run
    /// exactly as in production. It stops the loop after the turn ends and can
    /// inject `Ctrl+x` once the first streamed update proves the prompt is in
    /// flight.
    struct ChannelSource {
        receiver: tokio::sync::mpsc::UnboundedReceiver<TuiEvent>,
        sender: tokio::sync::mpsc::UnboundedSender<TuiEvent>,
        stop: Arc<AtomicBool>,
        cancel_on_first_update: bool,
    }

    impl EventSource for ChannelSource {
        async fn next_event(&mut self) -> anyhow::Result<TuiEvent> {
            let event = match self.receiver.recv().await {
                Some(event) => event,
                None => {
                    self.stop.store(true, Ordering::Relaxed);
                    return Ok(TuiEvent::Tick);
                }
            };
            if self.cancel_on_first_update && matches!(event, TuiEvent::Agent(_)) {
                self.cancel_on_first_update = false;
                let _ = self.sender.send(TuiEvent::Input(ctrl_x_event()));
            }
            if matches!(event, TuiEvent::AgentFinished(_)) {
                self.stop.store(true, Ordering::Relaxed);
            }
            Ok(event)
        }
    }

    fn ctrl_x_event() -> Event {
        Event::Key(KeyEvent {
            code: KeyCode::Char('x'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::empty(),
        })
    }

    fn agent_app() -> (Arc<StubRepository>, App, tempfile::TempDir, i64) {
        let repo = Arc::new(StubRepository::default());
        let workspace = tempfile::tempdir().unwrap();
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
                "## Context\n\nctx\n\n## Requirements\n\nreq\n\n## Benefits\n\nben",
                Status::Todo,
                Priority::High,
            )
            .unwrap()
            .id
            .unwrap();
        let mut app = App::new(repo.clone());
        app.set_agent_profiles(BTreeMap::from([(
            "sim".to_string(),
            AgentProfile {
                command: "unused".to_string(),
                args: Vec::new(),
                env: BTreeMap::new(),
                model: None,
            },
        )]));
        app.dispatch(Action::Navigate(Screen::VersionDashboard {
            project_id,
            version_id,
        }));
        (repo, app, workspace, task_id)
    }

    /// Starts a simulated turn the same way the loop does once a profile has
    /// been launched: register the session and send the prepared prompt.
    async fn start_simulated_turn(
        app: &mut App,
        sessions: &mut AgentSessions,
        repo: Arc<StubRepository>,
        workspace: &std::path::Path,
        task_id: i64,
        options: SimOptions,
    ) -> (crate::acp::SessionId, sim::SimAgent, String) {
        app.dispatch(Action::ImplementTask { task_id });
        let request = app.take_agent_request().expect("the run is queued");
        let expected_prompt = request.prepared.prompt.clone();
        let (client, agent) = sim::spawn(options).await;
        client.initialize().await.unwrap();
        let session = client.new_session(workspace).await.unwrap();
        sessions
            .start_prompt(
                client,
                session.clone(),
                &request.agent,
                request.prepared.task_id,
                request.prepared.prompt,
                repo,
            )
            .unwrap();
        app.agent_session_started(session.clone(), None);
        (session, agent, expected_prompt)
    }

    fn channel_sessions() -> (
        tokio::sync::mpsc::UnboundedSender<TuiEvent>,
        tokio::sync::mpsc::UnboundedReceiver<TuiEvent>,
        AgentSessions,
    ) {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let sessions = AgentSessions::new(sender.clone());
        (sender, receiver, sessions)
    }

    #[tokio::test]
    async fn c3_sends_a_task_to_a_simulated_agent_and_records_the_result() {
        let (repo, mut app, workspace, task_id) = agent_app();
        let (sender, receiver, mut sessions) = channel_sessions();
        let (session, mut agent, expected_prompt) = start_simulated_turn(
            &mut app,
            &mut sessions,
            repo.clone(),
            workspace.path(),
            task_id,
            SimOptions {
                updates: vec![
                    serde_json::json!({
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": "Implemented C3" },
                    }),
                    serde_json::json!({
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": " and verified it." },
                    }),
                ],
                ..SimOptions::default()
            },
        )
        .await;
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = ChannelSource {
            receiver,
            sender,
            stop: stop.clone(),
            cancel_on_first_update: false,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        drive(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut sessions,
        )
        .await
        .unwrap();

        // The turn ended and the session stayed open; closing it finishes the
        // single run row and writes the closing note.
        let closed = sessions.close(&session).await.expect("the session closes");
        app.agent_session_closed(&closed);
        assert_eq!(closed.status, AgentRunStatus::Finished);
        assert_eq!(
            repo.get_task(task_id).unwrap().status,
            Status::InReview,
            "the user keeps the final verification"
        );
        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].content.contains("end_turn"), "{notes:?}");
        assert!(
            notes[0].content.contains("Implemented C3 and verified it."),
            "{notes:?}"
        );
        assert!(app.agent_run().is_none(), "the run is closed");
        assert!(sessions.is_empty(), "the agent was shut down");
        let prompt = agent.prompt_params().expect("session/prompt was sent");
        assert_eq!(
            prompt["prompt"][0]["text"].as_str(),
            Some(expected_prompt.as_str())
        );
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn c3_ctrl_x_cancels_the_running_turn_and_notes_the_partial_output() {
        let (repo, mut app, workspace, task_id) = agent_app();
        let (sender, receiver, mut sessions) = channel_sessions();
        let (session, mut agent, _prompt) = start_simulated_turn(
            &mut app,
            &mut sessions,
            repo.clone(),
            workspace.path(),
            task_id,
            SimOptions {
                updates: vec![serde_json::json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "working" },
                })],
                wait_for_cancel: true,
                ..SimOptions::default()
            },
        )
        .await;
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = ChannelSource {
            receiver,
            sender,
            stop: stop.clone(),
            cancel_on_first_update: true,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        drive(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut sessions,
        )
        .await
        .unwrap();

        // Ctrl+x cancelled the turn but kept the session; closing it finishes
        // the run as cancelled and keeps the partial output in the note.
        let closed = sessions.close(&session).await.expect("the session closes");
        assert_eq!(closed.status, AgentRunStatus::Cancelled);
        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 1);
        assert!(notes[0].content.contains("cancelled"), "{notes:?}");
        assert!(notes[0].content.contains("working"), "{notes:?}");
        assert_eq!(repo.get_task(task_id).unwrap().status, Status::InProgress);
        assert!(agent.was_cancelled());
        assert!(agent.finished().await);
        let runs = repo.list_agent_runs(task_id).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, AgentRunStatus::Cancelled);
        assert!(runs[0].summary.as_deref().unwrap().contains("cancelled"));
    }

    #[tokio::test]
    async fn a_missing_binary_records_a_failed_attempt_and_keeps_the_tui_usable() {
        let (repo, mut app, _workspace, task_id) = agent_app();
        app.set_agent_profiles(BTreeMap::from([(
            "missing".to_string(),
            AgentProfile {
                command: "pmp-agent-that-does-not-exist".to_string(),
                args: Vec::new(),
                env: BTreeMap::new(),
                model: None,
            },
        )]));
        app.dispatch(Action::ImplementTask { task_id });
        let request = app.take_agent_request().expect("the run is queued");
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let worktrees = tempfile::tempdir().unwrap();
        let mut sessions = AgentSessions::new(sender).with_worktrees_dir(worktrees.path());
        start_agent_run(&mut app, &mut sessions, request).await;

        assert!(app.agent_run().is_none(), "the failed start is cleared");
        assert!(
            app.error().unwrap_or_default().contains("not found"),
            "{:?}",
            app.error()
        );
        assert_eq!(repo.get_task(task_id).unwrap().status, Status::Todo);
        let runs = repo.list_agent_runs(task_id).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, AgentRunStatus::Failed);
        assert!(runs[0].summary.as_deref().unwrap().contains("not found"));
        assert_eq!(repo.list_task_notes(task_id).unwrap().len(), 1);
        // Nothing was done in the worktree, so it is released again.
        assert!(
            !worktrees
                .path()
                .join(format!("run-{}", runs[0].id.unwrap()))
                .exists()
        );
    }

    #[tokio::test]
    async fn a_malformed_prompt_answer_closes_the_run_as_failed() {
        let (repo, mut app, workspace, task_id) = agent_app();
        let (sender, receiver, mut sessions) = channel_sessions();
        let (_session, mut agent, _prompt) = start_simulated_turn(
            &mut app,
            &mut sessions,
            repo.clone(),
            workspace.path(),
            task_id,
            SimOptions {
                garbage_on_prompt: Some("{\"jsonrpc\":".to_string()),
                ..SimOptions::default()
            },
        )
        .await;
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = ChannelSource {
            receiver,
            sender,
            stop: stop.clone(),
            cancel_on_first_update: false,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        drive(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut sessions,
        )
        .await
        .unwrap();

        let runs = repo.list_agent_runs(task_id).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, AgentRunStatus::Failed);
        assert!(
            runs[0].summary.as_deref().unwrap().contains("invalid JSON"),
            "{runs:?}"
        );
        assert_eq!(repo.get_task(task_id).unwrap().status, Status::InProgress);
        assert!(app.agent_run().is_none(), "the loop recovers");
        assert!(sessions.is_empty(), "the failed child is gone");
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn a_prompt_timeout_closes_the_run_as_failed() {
        let (repo, mut app, workspace, task_id) = agent_app();
        let (sender, receiver, mut sessions) = channel_sessions();
        app.dispatch(Action::ImplementTask { task_id });
        let request = app.take_agent_request().expect("the run is queued");
        let (client, mut agent) = sim::spawn(SimOptions {
            wait_for_cancel: true,
            ..SimOptions::default()
        })
        .await;
        client.initialize().await.unwrap();
        let session = client.new_session(workspace.path()).await.unwrap();
        let client = client.with_prompt_timeout(Duration::from_millis(100));
        sessions
            .start_prompt(
                client,
                session.clone(),
                &request.agent,
                task_id,
                request.prepared.prompt,
                repo.clone(),
            )
            .unwrap();
        app.agent_session_started(session, None);
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = ChannelSource {
            receiver,
            sender,
            stop: stop.clone(),
            cancel_on_first_update: false,
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();

        drive(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut sessions,
        )
        .await
        .unwrap();

        let runs = repo.list_agent_runs(task_id).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, AgentRunStatus::Failed);
        assert!(
            runs[0].summary.as_deref().unwrap().contains("timed out"),
            "{runs:?}"
        );
        assert_eq!(repo.get_task(task_id).unwrap().status, Status::InProgress);
        assert!(app.agent_run().is_none(), "the loop recovers");
        assert!(sessions.is_empty(), "the hung child is shut down");
        assert!(agent.finished().await);
    }

    /// A terminal run with a retained worktree, real session id and linked
    /// transcript, ready for the TUI resume flow.
    fn retained_sim_run(
        repo: &Arc<StubRepository>,
        task_id: i64,
        worktrees: &std::path::Path,
        runs_dir: &std::path::Path,
        model: Option<&str>,
    ) -> (i64, std::path::PathBuf) {
        use crate::application::runs;
        let prepared = runs::prepare(repo.as_ref(), task_id).unwrap();
        let run = runs::begin(repo.as_ref(), task_id, "sim", "sess-old").unwrap();
        let run_id = run.id.unwrap();
        let workspace = runs::provision(repo.as_ref(), run_id, &prepared, worktrees).unwrap();
        if let Some(model) = model {
            runs::attach_model(repo.as_ref(), run_id, Some(model)).unwrap();
        }
        let transcript = runs_dir.join(format!("{run_id}.jsonl"));
        std::fs::write(&transcript, "").unwrap();
        runs::attach_transcript(repo.as_ref(), run_id, transcript.to_str().unwrap()).unwrap();
        repo.finish_agent_run(
            run_id,
            AgentRunStatus::Finished,
            Some("end_turn"),
            "old summary",
            "old note",
        )
        .unwrap();
        (run_id, workspace.path)
    }

    fn resume_test_sessions(
        sender: tokio::sync::mpsc::UnboundedSender<TuiEvent>,
        client: crate::acp::AcpClient,
        runs_dir: &std::path::Path,
    ) -> AgentSessions {
        AgentSessions::new(sender)
            .with_runs_dir(runs_dir)
            .with_mcp_executable("/usr/bin/pmp")
            .with_mcp_data_dir(runs_dir)
            .with_test_client(client)
    }

    #[tokio::test]
    async fn r_reopens_a_retained_run_live_with_replay_and_reopened_state() {
        let (repo, mut app, _workspace, task_id) = agent_app();
        let worktrees = tempfile::tempdir().unwrap();
        let runs_dir = tempfile::tempdir().unwrap();
        let (run_id, _path) = retained_sim_run(
            &repo,
            task_id,
            worktrees.path(),
            runs_dir.path(),
            Some("gone"),
        );
        app.open_agent_panel(task_id);
        let before = render_app_to_string(&mut app);
        assert!(before.contains("r reopen"), "{before}");
        assert!(before.contains("run #1"), "{before}");

        let (client, mut agent) = sim::spawn(SimOptions {
            load_updates: vec![serde_json::json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "replayed history" },
            })],
            config_options: vec![serde_json::json!({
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
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut sessions = resume_test_sessions(sender, client, runs_dir.path());
        let stop = Arc::new(AtomicBool::new(false));
        let mut source =
            VecEventSource::with_stop(vec![key_event(KeyCode::Char('r'))], stop.clone());
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        drive(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut sessions,
        )
        .await
        .unwrap();
        drop(receiver);

        let session = crate::acp::SessionId::new("sess-old");
        assert!(sessions.contains(&session));
        let run = app.agent_run().expect("the resumed session is live");
        assert_eq!(
            run.state,
            crate::screens::components::agent::AgentRunState::WaitingReply
        );
        assert_eq!(run.turn, 0, "no prompt was sent automatically");
        assert_eq!(run.run_id, Some(run_id));
        assert_eq!(run.model.as_deref(), Some("sonnet"));
        let view = app.agent_panel_view().expect("panel stays open");
        assert!(view.show_live);
        assert!(!view.history_open);
        assert!(view.follow_up.is_some());
        assert_eq!(view.history[0].status, AgentRunStatus::Finished);
        assert_eq!(
            view.history[0]
                .workspace
                .as_ref()
                .map(|workspace| workspace.state),
            Some(crate::domain::agent_run::CleanupState::Retained)
        );
        let messages = app
            .agent_activity()
            .get(&session)
            .expect("the replay seeded the live activity")
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>();
        assert!(
            messages
                .iter()
                .any(|text| text.contains("replayed history")),
            "{messages:?}"
        );
        let after = render_app_to_string(&mut app);
        assert!(after.contains("reopened"), "{after}");
        assert!(!after.contains("turn 0"), "{after}");
        assert!(
            app.toasts()
                .iter()
                .any(|toast| toast.message.contains("gone") && toast.message.contains("sonnet")),
            "{:?}",
            app.toasts()
                .iter()
                .map(|toast| toast.message.as_str())
                .collect::<Vec<_>>()
        );
        let transcript =
            std::fs::read_to_string(runs_dir.path().join(format!("{run_id}.jsonl"))).unwrap();
        assert!(
            transcript.contains("\"type\":\"session_resume\""),
            "{transcript}"
        );
        assert!(!transcript.contains("replayed history"), "{transcript}");

        let closed = sessions.close(&session).await.expect("closes");
        app.agent_session_closed(&closed);
        let row = repo.get_agent_run(run_id).unwrap();
        assert_eq!(row.status, AgentRunStatus::Finished);
        assert_eq!(row.summary.as_deref(), Some("old summary"));
        assert_eq!(
            row.workspace.as_ref().map(|workspace| workspace.state),
            Some(crate::domain::agent_run::CleanupState::Retained)
        );
        assert_eq!(repo.list_task_notes(task_id).unwrap().len(), 1);
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn full_loop_reopens_follows_up_and_closes_with_note_and_retained() {
        let (repo, mut app, _workspace, task_id) = agent_app();
        let worktrees = tempfile::tempdir().unwrap();
        let runs_dir = tempfile::tempdir().unwrap();
        let (run_id, _path) =
            retained_sim_run(&repo, task_id, worktrees.path(), runs_dir.path(), None);
        app.open_agent_panel(task_id);

        let (client, mut agent) = sim::spawn(SimOptions {
            load_updates: vec![serde_json::json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "old replay" },
            })],
            updates: vec![serde_json::json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": "new output" },
            })],
            ..SimOptions::default()
        })
        .await;
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut sessions = resume_test_sessions(sender.clone(), client, runs_dir.path());
        for event in [
            key_event(KeyCode::Char('r')),
            key_event(KeyCode::Char('i')),
            key_event(KeyCode::Char('g')),
            key_event(KeyCode::Char('o')),
            key_event(KeyCode::Enter),
        ] {
            sender.send(TuiEvent::Input(event)).unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = ChannelSource {
            receiver,
            sender,
            stop: stop.clone(),
            cancel_on_first_update: false,
        };
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        drive(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut sessions,
        )
        .await
        .unwrap();

        let session = crate::acp::SessionId::new("sess-old");
        let run = app.agent_run().expect("the session stays open");
        assert_eq!(
            run.state,
            crate::screens::components::agent::AgentRunState::WaitingReply
        );
        assert_eq!(run.turn, 1, "the first follow-up starts turn 1");
        assert!(sessions.contains(&session));
        assert_eq!(agent.prompt_params().unwrap()["prompt"][0]["text"], "go");
        let activity = app.agent_activity().get(&session).unwrap();
        let text = activity
            .messages
            .iter()
            .map(|message| message.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("old replay"), "{text}");
        assert!(text.contains("new output"), "{text}");
        let running = repo.get_agent_run(run_id).unwrap();
        assert_eq!(running.status, AgentRunStatus::Running);
        assert_eq!(
            running.workspace.as_ref().map(|workspace| workspace.state),
            Some(crate::domain::agent_run::CleanupState::Active)
        );

        let closed = sessions.close(&session).await.expect("closes");
        app.agent_session_closed(&closed);
        assert_eq!(closed.status, AgentRunStatus::Finished);
        assert_eq!(closed.turns, 1);
        let row = repo.get_agent_run(run_id).unwrap();
        assert_eq!(row.status, AgentRunStatus::Finished);
        assert_eq!(
            row.workspace.as_ref().map(|workspace| workspace.state),
            Some(crate::domain::agent_run::CleanupState::Retained)
        );
        assert_ne!(row.summary.as_deref(), Some("old summary"));
        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(
            notes.iter().any(|note| note.content.contains("new output")),
            "{notes:?}"
        );
        assert!(agent.finished().await);
    }

    #[tokio::test]
    async fn reopening_rejections_become_toasts_and_leave_the_run_untouched() {
        for options in [
            SimOptions {
                load_session: false,
                ..SimOptions::default()
            },
            SimOptions {
                fail_load_session: Some("unknown session sess-old".to_string()),
                ..SimOptions::default()
            },
        ] {
            let (repo, mut app, _workspace, task_id) = agent_app();
            let worktrees = tempfile::tempdir().unwrap();
            let runs_dir = tempfile::tempdir().unwrap();
            let (run_id, path) =
                retained_sim_run(&repo, task_id, worktrees.path(), runs_dir.path(), None);
            let transcript_path = runs_dir.path().join(format!("{run_id}.jsonl"));
            std::fs::write(&transcript_path, "{\"historical\":true}\n").unwrap();
            let before = std::fs::read_to_string(&transcript_path).unwrap();
            app.open_agent_panel(task_id);

            let (client, mut agent) = sim::spawn(options).await;
            let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
            let mut sessions = resume_test_sessions(sender, client, runs_dir.path());
            let stop = Arc::new(AtomicBool::new(false));
            let mut source =
                VecEventSource::with_stop(vec![key_event(KeyCode::Char('r'))], stop.clone());
            let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

            drive(
                &mut app,
                &mut terminal,
                &mut source,
                &stop,
                &UiContext::default(),
                &mut sessions,
            )
            .await
            .unwrap();

            assert!(app.agent_run().is_none(), "no live session is left");
            assert!(sessions.is_empty());
            let error = app.error().unwrap_or_default();
            assert!(
                error.contains("loadSession") || error.contains("unknown session"),
                "{error}"
            );
            let row = repo.get_agent_run(run_id).unwrap();
            assert_eq!(row.status, AgentRunStatus::Finished);
            assert_eq!(row.summary.as_deref(), Some("old summary"));
            assert_eq!(
                row.workspace.as_ref().map(|workspace| workspace.state),
                Some(crate::domain::agent_run::CleanupState::Retained)
            );
            assert!(path.is_dir());
            assert_eq!(
                std::fs::read_to_string(&transcript_path).unwrap(),
                before,
                "a failed reopen leaves the transcript intact"
            );
            assert_eq!(repo.list_task_notes(task_id).unwrap().len(), 1);
            assert!(agent.finished().await);
        }
    }

    #[tokio::test]
    async fn a_failed_row_reopen_leaves_the_session_open_with_a_toast() {
        let (repo, mut app, _workspace, task_id) = agent_app();
        let worktrees = tempfile::tempdir().unwrap();
        let runs_dir = tempfile::tempdir().unwrap();
        let (run_id, _path) =
            retained_sim_run(&repo, task_id, worktrees.path(), runs_dir.path(), None);
        app.open_agent_panel(task_id);

        let (client, mut agent) = sim::spawn(SimOptions::default()).await;
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut sessions = resume_test_sessions(sender, client, runs_dir.path());
        let stop = Arc::new(AtomicBool::new(false));
        let mut source =
            VecEventSource::with_stop(vec![key_event(KeyCode::Char('r'))], stop.clone());
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        drive(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut sessions,
        )
        .await
        .unwrap();
        let session = crate::acp::SessionId::new("sess-old");
        assert!(sessions.contains(&session));

        // The retained worktree disappears between opening the live session
        // and its first follow-up, so the persisted row cannot be reopened.
        repo.set_agent_run_cleanup_state(run_id, crate::domain::agent_run::CleanupState::Removed)
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let mut source = VecEventSource::with_stop(
            vec![
                key_event(KeyCode::Char('i')),
                key_event(KeyCode::Char('g')),
                key_event(KeyCode::Char('o')),
                key_event(KeyCode::Enter),
            ],
            stop.clone(),
        );
        drive(
            &mut app,
            &mut terminal,
            &mut source,
            &stop,
            &UiContext::default(),
            &mut sessions,
        )
        .await
        .unwrap();

        assert!(sessions.contains(&session), "the session stays open");
        assert!(agent.prompt_params().is_none(), "no prompt was sent");
        let run = app.agent_run().expect("the session stays visible");
        assert_eq!(
            run.state,
            crate::screens::components::agent::AgentRunState::WaitingReply
        );
        assert_eq!(run.turn, 0);
        assert!(
            app.error().unwrap_or_default().contains("retained"),
            "{:?}",
            app.error()
        );
        let row = repo.get_agent_run(run_id).unwrap();
        assert_eq!(row.status, AgentRunStatus::Finished);
        assert_eq!(
            row.workspace.as_ref().map(|workspace| workspace.state),
            Some(crate::domain::agent_run::CleanupState::Removed)
        );
        sessions.close(&session).await;
        assert!(agent.finished().await);
    }
}
