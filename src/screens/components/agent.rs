// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Status strip, session panel and profile picker for an ACP task run.
//!
//! The strip above the footer shows the live state while the user keeps
//! navigating; the panel is a single chat conversation with the live session
//! or the newest saved transcript, plus a history overlay for older runs.

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
};

use crate::acp::Usage;
use crate::domain::agent_run::RunWorkspace;
use crate::screens::UiContext;
use crate::screens::components::popup::{
    centered_rect, centered_rect_percent, render_popup_scaffold,
};
use crate::screens::components::scroll::wrapped_line_count;
use crate::screens::components::text::chars_before;
use crate::tui::transcript::{self, Actor, Message, MessageKind};

/// Lifecycle of the run as the strip shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRunState {
    /// The agent process is starting and the session is not created yet.
    Starting,
    /// The prompt is running and updates are streaming.
    Running,
    /// The agent asked for a permission and the dialog is waiting.
    WaitingPermission,
    /// The session exists and the user must choose a model before the prompt.
    ChoosingModel,
    /// The turn ended and the session waits for a follow-up.
    WaitingReply,
    /// `Ctrl+x` asked the agent to stop; the turn is still winding down.
    Cancelling,
    /// The session is closed; kept for the short window before the panel
    /// reloads its history.
    Finished,
}

impl AgentRunState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::ChoosingModel => "choosing model",
            Self::WaitingPermission => "waiting permission",
            Self::WaitingReply => "waiting reply",
            Self::Cancelling => "cancelling",
            Self::Finished => "finished",
        }
    }

    /// Whether the agent is in the middle of something and a follow-up must
    /// wait its turn.
    pub fn is_busy(self) -> bool {
        matches!(
            self,
            Self::Starting
                | Self::Running
                | Self::ChoosingModel
                | Self::WaitingPermission
                | Self::Cancelling
        )
    }
}

/// What the strip needs, borrowed from the app so rendering stays stateless.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AgentStatus<'a> {
    pub agent: &'a str,
    pub task_id: i64,
    pub task_name: &'a str,
    pub state: AgentRunState,
    /// Effective model of the live session, when the agent announced one.
    pub model: Option<&'a str>,
    /// Context-window usage reported by the agent, when it sent one.
    pub usage: Option<&'a Usage>,
    /// Automatic close of the idle session, when one is configured.
    pub idle: Option<IdleCountdown>,
}

/// One step of the plan reported by the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanStep {
    pub content: String,
    /// `pending`, `in_progress` or `completed`, as sent by the agent.
    pub status: String,
}

/// One tool call reported by the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallView {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub status: String,
}

/// Countdown of the automatic close of an idle session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleCountdown {
    /// The idle timeout is configured; zero disables the automatic close.
    pub enabled: bool,
    /// The user chose to keep this wait open.
    pub keep_open: bool,
    /// A focused composer or a non-empty draft froze the countdown.
    pub paused: bool,
    /// Time left before the session closes; `None` when disabled or kept open.
    pub remaining: Option<std::time::Duration>,
}

/// The live session a panel shows, borrowed from the app.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveSession<'a> {
    pub agent: &'a str,
    pub state: AgentRunState,
    /// Persisted run id, once the session created its run row.
    pub run_id: Option<i64>,
    /// Worktree and branch of the run, when it has an isolated workspace.
    pub workspace: Option<&'a RunWorkspace>,
    /// Effective model of the session, when known.
    pub model: Option<&'a str>,
    /// Context-window usage reported by the agent, when it sent one.
    pub usage: Option<&'a Usage>,
    /// Whether the transport closed before the turn was reported as finished.
    pub closed: bool,
    /// 1-based turn of the session.
    pub turn: u32,
    /// Follow-ups waiting for the current turn to end.
    pub queued: usize,
    pub output: &'a str,
    /// The conversation attributed per participant.
    pub messages: &'a [Message],
    /// Automatic close of the idle session, when one is configured.
    pub idle: Option<IdleCountdown>,
}

/// The follow-up box under the live output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FollowUpView<'a> {
    pub text: &'a str,
    /// Cursor position, counted in characters.
    pub cursor: usize,
    pub focused: bool,
    pub queued: usize,
    pub turn: u32,
    /// The session is idle: Enter starts a turn instead of queueing.
    pub idle: bool,
}

/// Everything the session panel renders. The history is the persisted
/// `agent_runs` of the task, newest first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AgentPanelView<'a> {
    pub task_id: i64,
    pub task_name: &'a str,
    pub active: Option<ActiveSession<'a>>,
    pub history: &'a [crate::domain::agent_run::AgentRun],
    /// Index in `history` of the run whose transcript can be shown.
    pub selected_run: usize,
    /// Transcript text of the selected finished run, when it was loaded.
    pub transcript: Option<&'a str>,
    /// Whether the chat follows the live session instead of a transcript.
    pub show_live: bool,
    /// Whether the history overlay is open.
    pub history_open: bool,
    /// Lines scrolled up from the newest output; `0` follows the tail.
    pub scroll: usize,
    /// Whether Output shows the agent's thinking; hidden by default.
    pub show_thinking: bool,
    /// The follow-up box, present while the session is open.
    pub follow_up: Option<FollowUpView<'a>>,
    /// Question about cleaning up the selected run, while it awaits an answer.
    pub cleanup: Option<&'a str>,
    /// Whether the live session is idle on an `in_review` task, ready for the
    /// user to accept the work and mark it done.
    pub awaiting_review: bool,
}

/// Height the strip reserves in the frame. Zero when no run is active.
pub const STATUS_HEIGHT: u16 = 2;

/// Renders the live run strip in `area`, exactly two rows tall.
pub fn render_status(frame: &mut Frame, area: Rect, status: &AgentStatus<'_>, ui: &UiContext) {
    if area.height == 0 {
        return;
    }
    let (glyph, style) = match status.state {
        AgentRunState::Cancelling => (ui.glyphs().warning, ui.warning_style()),
        AgentRunState::WaitingReply => (ui.glyphs().status_done, ui.success_style()),
        AgentRunState::Finished => (ui.glyphs().success, ui.success_style()),
        AgentRunState::Starting
        | AgentRunState::Running
        | AgentRunState::ChoosingModel
        | AgentRunState::WaitingPermission => (ui.spinner_glyph(), ui.accent_style()),
    };
    let mut hint = match status.state {
        AgentRunState::Starting => "a details · please wait".to_string(),
        AgentRunState::Running => "a details · Ctrl+x cancel".to_string(),
        AgentRunState::ChoosingModel => "a details · choose a model".to_string(),
        AgentRunState::WaitingPermission => "a details · permission asked".to_string(),
        AgentRunState::WaitingReply => "a details · i reply · Ctrl+d close".to_string(),
        AgentRunState::Cancelling => "a details · stopping…".to_string(),
        AgentRunState::Finished => "a details · session closed".to_string(),
    };
    if let Some(label) = idle_label(status.idle) {
        hint.push_str(" · ");
        hint.push_str(&label);
        if status
            .idle
            .is_some_and(|idle| idle.enabled && !idle.keep_open)
        {
            hint.push_str(" · o keep open");
        }
    }
    let model = status
        .model
        .filter(|model| !model.is_empty())
        .map(|model| format!(" · {model}"))
        .unwrap_or_default();
    let usage = usage_label(status.usage);
    let first = Line::from(vec![
        Span::styled(format!("{glyph} "), style),
        Span::styled(
            format!(
                "{} · #{} {} · {}{model}{usage}",
                status.agent,
                status.task_id,
                status.task_name,
                status.state.label(),
            ),
            ui.text_style().add_modifier(Modifier::BOLD),
        ),
    ]);
    let second = Line::from(Span::styled(hint, ui.accent_style()));
    frame.render_widget(Paragraph::new(vec![first, second]), area);
}

/// Renders the session as a full screen: compact run context, the chat
/// conversation, the follow-up composer and essential shortcuts. It fills the
/// body of the frame; the top bar keeps the breadcrumb and the strip keeps the
/// live state.
pub fn render_panel(frame: &mut Frame, area: Rect, panel: &AgentPanelView<'_>, ui: &UiContext) {
    let input_height = u16::from(panel.follow_up.is_some()) * 3;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Length(input_height),
            Constraint::Length(1),
        ])
        .split(area);
    let (header_area, content_area, input_area, footer_area) =
        (chunks[0], chunks[1], chunks[2], chunks[3]);

    render_panel_header(frame, header_area, panel, ui);
    render_output(frame, content_area, panel, ui);
    if let Some(follow_up) = &panel.follow_up {
        render_follow_up(frame, input_area, follow_up, ui);
    }
    render_panel_footer(frame, footer_area, panel, ui);
    if panel.history_open {
        render_history_overlay(frame, area, panel, ui);
    }
}

fn render_panel_header(frame: &mut Frame, area: Rect, panel: &AgentPanelView<'_>, ui: &UiContext) {
    let lines = if panel.show_live {
        match panel.active {
            Some(active) => {
                let (glyph, style) = match active.state {
                    AgentRunState::Cancelling => (ui.glyphs().warning, ui.warning_style()),
                    AgentRunState::WaitingReply | AgentRunState::Finished => {
                        (ui.glyphs().status_done, ui.success_style())
                    }
                    AgentRunState::Starting
                    | AgentRunState::Running
                    | AgentRunState::ChoosingModel
                    | AgentRunState::WaitingPermission => (ui.spinner_glyph(), ui.accent_style()),
                };
                let closed = if active.closed {
                    " · connection closed"
                } else {
                    ""
                };
                let queued = if active.queued > 0 {
                    format!(" · {} queued", active.queued)
                } else {
                    String::new()
                };
                let workspace = active.workspace.map(workspace_context).unwrap_or_default();
                let run = active
                    .run_id
                    .map(|id| format!("run #{id}"))
                    .unwrap_or_else(|| "run pending".to_string());
                let turn = if active.turn == 0 && active.run_id.is_some() {
                    "reopened".to_string()
                } else {
                    format!("turn {}", active.turn)
                };
                vec![
                    Line::from(vec![
                        Span::styled(format!("{glyph} "), style),
                        Span::styled(
                            format!(
                                "{run} · {} · {}{workspace}{}",
                                active.agent,
                                active.state.label(),
                                usage_label(active.usage),
                            ),
                            ui.text_style().add_modifier(Modifier::BOLD),
                        ),
                    ]),
                    Line::from(vec![
                        Span::styled(panel.task_name.to_string(), ui.muted_style()),
                        Span::styled(format!(" · {turn}{queued}{closed}"), ui.muted_style()),
                        Span::styled(
                            idle_label(active.idle)
                                .map(|label| format!(" · {label}"))
                                .unwrap_or_default(),
                            ui.warning_style(),
                        ),
                    ]),
                ]
            }
            None => vec![
                Line::styled(
                    "No live session for this task.",
                    ui.muted_style().add_modifier(Modifier::BOLD),
                ),
                Line::styled(
                    "Press i on the task to send it to an agent.",
                    ui.muted_style(),
                ),
            ],
        }
    } else if let Some(run) = panel.history.get(panel.selected_run) {
        let status = run.status.label();
        let ended = run.finished_at.as_deref().unwrap_or("still running");
        let workspace = run
            .workspace
            .as_ref()
            .map(workspace_context)
            .unwrap_or_default();
        let run_label = run
            .id
            .map(|id| format!("run #{id}"))
            .unwrap_or_else(|| "run pending".to_string());
        vec![
            Line::from(vec![Span::styled(
                format!("{run_label} · {} · {status}{workspace}", run.agent_profile),
                ui.text_style().add_modifier(Modifier::BOLD),
            )]),
            Line::from(vec![
                Span::styled(panel.task_name.to_string(), ui.muted_style()),
                Span::styled(
                    format!(" · started {} → {ended}", run.started_at),
                    ui.muted_style(),
                ),
            ]),
        ]
    } else {
        vec![
            Line::styled(
                "No saved runs for this task.",
                ui.muted_style().add_modifier(Modifier::BOLD),
            ),
            Line::styled(
                "Press i on the task to send it to an agent.",
                ui.muted_style(),
            ),
        ]
    };
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_panel_footer(frame: &mut Frame, area: Rect, panel: &AgentPanelView<'_>, ui: &UiContext) {
    if let Some(question) = panel.cleanup {
        frame.render_widget(Paragraph::new(question).style(ui.warning_style()), area);
        return;
    }
    let focused = panel.follow_up.is_some_and(|input| input.focused);
    let mut hints = if focused {
        vec!["Enter send/queue", "Esc leave input"]
    } else {
        let mut hints = vec!["h history", "E editor", "Esc back", "↑↓ scroll"];
        hints.push(if panel.show_thinking {
            "t hide thinking"
        } else {
            "t thinking"
        });
        hints
    };
    if panel.scroll > 0 {
        hints.push("End follow");
    }
    if !panel.show_live && !focused && selected_run_resumable(panel) {
        hints.push("r reopen");
    }
    if panel.active.is_some() && !panel.show_live {
        hints.push("l live");
    }
    if panel.follow_up.is_some() && !focused {
        hints.push("i reply");
    }
    if panel.awaiting_review && panel.show_live && !panel.history_open && !focused {
        hints.push("y accept · done");
    }
    if panel.active.is_some_and(|active| {
        active
            .idle
            .is_some_and(|idle| idle.enabled && !idle.keep_open)
    }) {
        hints.push("o keep open");
    }
    if panel.active.is_some() {
        hints.push("Ctrl+d close");
    }
    if let Some(active) = panel.active
        && active.state != AgentRunState::Cancelling
        && active.state != AgentRunState::WaitingReply
    {
        hints.push("Ctrl+x cancel");
    }
    frame.render_widget(
        Paragraph::new(hints.join("  "))
            .style(ui.muted_style())
            .alignment(Alignment::Center),
        area,
    );
}

/// Draws the follow-up box: the draft, the cursor while it has focus and the
/// state of the queue. Sending is allowed while the agent works (it queues) or
/// right after a turn ends (it starts a new one).
fn render_follow_up(frame: &mut Frame, area: Rect, input: &FollowUpView<'_>, ui: &UiContext) {
    if area.height == 0 {
        return;
    }
    let (title, title_style) = if input.focused {
        (" write a follow-up ", ui.accent_style())
    } else {
        (" follow-up (i) ", ui.muted_style())
    };
    let block = ratatui::widgets::Block::default()
        .title(ratatui::text::Span::styled(title, title_style))
        .borders(ratatui::widgets::Borders::TOP)
        .border_style(if input.focused {
            ui.border_focus_style()
        } else {
            ui.muted_style()
        });
    let text = if input.text.is_empty() {
        if input.focused {
            "".to_string()
        } else {
            "Press i to write a follow-up; Enter queues it while the agent works.".to_string()
        }
    } else {
        input.text.to_string()
    };
    let prefix = "[user] ";
    let line_style = if input.text.is_empty() && !input.focused {
        ui.muted_style()
    } else {
        ui.text_style()
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![Span::styled(
            format!("{prefix}{text}"),
            line_style,
        )]))
        .block(block)
        .wrap(Wrap { trim: false }),
        area,
    );
    if input.focused {
        let before = format!("{prefix}{}", chars_before(input.text, input.cursor));
        let x = area
            .x
            .saturating_add(unicode_width::UnicodeWidthStr::width(before.as_str()) as u16);
        let y = area.y.saturating_add(1);
        if x < area.right() {
            frame.set_cursor_position((x, y));
        }
    }
    let queued = if input.queued > 0 {
        format!(" · {} queued", input.queued)
    } else {
        String::new()
    };
    let hint = if input.idle {
        format!(
            "Enter send (starts turn {}){queued} · Esc leave input",
            input.turn + 1
        )
    } else {
        format!("Enter queue while the agent works{queued} · Esc leave input")
    };
    let hint_area = Rect {
        y: area.y.saturating_add(2),
        height: 1,
        ..area
    };
    frame.render_widget(Paragraph::new(hint).style(ui.muted_style()), hint_area);
}

fn render_output(frame: &mut Frame, area: Rect, panel: &AgentPanelView<'_>, ui: &UiContext) {
    let owned: Vec<Message>;
    let messages: &[Message] = if panel.show_live {
        panel.active.map_or(&[], |active| active.messages)
    } else {
        owned = panel
            .transcript
            .map(transcript::messages)
            .unwrap_or_default();
        &owned
    };
    if messages.is_empty() {
        let placeholder = if panel.show_live {
            "Waiting for the agent's output…"
        } else if panel.history.is_empty() {
            "No runs recorded for this task yet."
        } else {
            "This run has no saved transcript."
        };
        frame.render_widget(Paragraph::new(placeholder).style(ui.muted_style()), area);
        return;
    }

    // Thinking is hidden by default; the filter is view-only, so the JSONL
    // transcript and the closing note keep every block.
    let visible: Vec<&Message> = messages
        .iter()
        .filter(|message| !message.text.is_empty())
        .filter(|message| panel.show_thinking || message.kind != MessageKind::Thought)
        .collect();
    let hidden = if panel.show_thinking {
        0
    } else {
        messages
            .iter()
            .filter(|message| message.kind == MessageKind::Thought)
            .count()
    };
    let thinking = !panel.show_thinking && is_thinking(panel, messages);
    let ellipsis = if ui.glyphs().is_ascii() { "..." } else { "…" };
    let blocks = if hidden == 1 { "block" } else { "blocks" };
    if visible.is_empty() {
        let placeholder = if thinking {
            format!(
                "Agent is thinking{ellipsis} Press t to show it \
                 ({hidden} hidden {blocks})."
            )
        } else {
            format!(
                "The agent has only been thinking so far ({hidden} hidden {blocks}). \
                 Press t to show it."
            )
        };
        frame.render_widget(
            Paragraph::new(placeholder)
                .style(ui.muted_style())
                .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }

    // A compact line reports the hidden blocks without flooding the screen.
    let mut body_area = area;
    if hidden > 0 && area.height > 1 {
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!("{ellipsis} {hidden} thinking {blocks} hidden · t shows them"),
                ui.muted_style().add_modifier(Modifier::ITALIC),
            )),
            Rect { height: 1, ..area },
        );
        body_area = Rect {
            y: area.y.saturating_add(1),
            height: area.height.saturating_sub(1),
            ..area
        };
    }

    let mut lines = conversation_lines(&visible, ui);
    if thinking {
        lines.push(Line::default());
        lines.push(Line::styled(
            format!("Agent is thinking{ellipsis} Press t to show it"),
            ui.muted_style().add_modifier(Modifier::ITALIC),
        ));
    }
    let text = ratatui::text::Text::from(lines);
    let total_lines = wrapped_line_count(&text.to_string(), body_area.width);
    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .scroll((tail_offset(panel.scroll, total_lines, body_area.height), 0)),
        body_area,
    );
}

/// Whether the agent is currently thinking: its last message is a hidden
/// thought, and a live run has not ended the turn or moved to a tool call.
fn is_thinking(panel: &AgentPanelView<'_>, messages: &[Message]) -> bool {
    if !messages
        .last()
        .is_some_and(|message| message.kind == MessageKind::Thought)
    {
        return false;
    }
    if panel.show_live {
        return panel
            .active
            .is_some_and(|active| active.state == AgentRunState::Running);
    }
    panel.transcript.is_some_and(transcript::ends_in_thinking)
}

/// Builds the styled conversation lines. The label, marker and spacing tell
/// the participants apart even with colors disabled or the ASCII glyph set.
/// Thinking bodies are muted and italic, apart from the agent's answers.
fn conversation_lines(messages: &[&Message], ui: &UiContext) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if index > 0 {
            lines.push(Line::default());
        }
        let (marker, label, style) = message_style(message, ui);
        lines.push(Line::from(vec![
            Span::styled(format!("{marker} "), style),
            Span::styled(label.to_string(), style.add_modifier(Modifier::BOLD)),
        ]));
        let body = displayed_text(message, ui);
        let body_style = if message.kind == MessageKind::Thought {
            ui.muted_style().add_modifier(Modifier::ITALIC)
        } else {
            ui.text_style()
        };
        for line in body.lines() {
            lines.push(Line::styled(format!("  {line}"), body_style));
        }
    }
    lines
}

fn message_style(message: &Message, ui: &UiContext) -> (&'static str, &'static str, Style) {
    match (message.actor, message.kind) {
        (Actor::Agent, MessageKind::Thought) => (
            ui.glyphs().selection,
            "AGENT · THINKING",
            ui.muted_style().add_modifier(Modifier::ITALIC),
        ),
        (Actor::Agent, _) => (ui.glyphs().selection, "AGENT", ui.accent_style()),
        (Actor::User, _) => (ui.glyphs().selection, "YOU", ui.success_style()),
        (Actor::Pmp, _) => (ui.glyphs().selection, "PMP", ui.warning_style()),
        (Actor::System, _) => (ui.glyphs().info, "SYSTEM", ui.muted_style()),
    }
}

/// The implementation brief is long and repetitive in the output tab, so it
/// is shown as its first lines plus how much remains. The transcript keeps it
/// whole on disk.
fn displayed_text(message: &Message, ui: &UiContext) -> String {
    const MAX_BRIEF_LINES: usize = 6;
    if message.actor != Actor::Pmp {
        return message.text.trim_end().to_string();
    }
    let total = message.text.lines().count();
    if total <= MAX_BRIEF_LINES {
        return message.text.trim_end().to_string();
    }
    let mut text = message
        .text
        .lines()
        .take(MAX_BRIEF_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    let ellipsis = if ui.glyphs().is_ascii() { "..." } else { "…" };
    text.push_str(&format!(
        "\n{ellipsis} ({} more lines)",
        total - MAX_BRIEF_LINES
    ));
    text
}

/// Human label for the idle countdown, shared by the strip, the header and the
/// footer. `None` when there is nothing to say.
fn idle_label(idle: Option<IdleCountdown>) -> Option<String> {
    let idle = idle?;
    if !idle.enabled {
        return Some("auto-close off".to_string());
    }
    if idle.keep_open {
        return Some("staying open".to_string());
    }
    if idle.paused {
        return Some(match idle.remaining {
            Some(remaining) => format!("auto-close paused · {} left", countdown(remaining)),
            None => "auto-close paused".to_string(),
        });
    }
    idle.remaining
        .map(|remaining| format!("closes in {}", countdown(remaining)))
}

/// `m:ss` for a remaining duration, rounding up so the last second is shown.
fn countdown(remaining: std::time::Duration) -> String {
    let secs = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Converts a scroll offset measured up from the newest row into the top row
/// `Paragraph::scroll` expects. `0` follows the tail.
fn tail_offset(scroll: usize, total_lines: usize, viewport_height: u16) -> u16 {
    let max_scroll = total_lines.saturating_sub(viewport_height as usize);
    let from_bottom = scroll.min(max_scroll);
    u16::try_from(max_scroll - from_bottom).unwrap_or(u16::MAX)
}

/// Shortens `text` to at most `max` characters, appending `ellipsis` when it
/// was cut. Counting characters keeps the width right for non-ASCII text.
fn shorten(text: &str, max: usize, ellipsis: &str) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let keep = max.saturating_sub(ellipsis.chars().count());
    let mut shortened: String = text.chars().take(keep).collect();
    shortened.push_str(ellipsis);
    shortened
}

fn render_history_overlay(
    frame: &mut Frame,
    area: Rect,
    panel: &AgentPanelView<'_>,
    ui: &UiContext,
) {
    let popup = centered_rect_percent(80, area);
    let inner = render_popup_scaffold(frame, popup, "Run history", ui);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    let list_area = chunks[0];
    if panel.history.is_empty() {
        frame.render_widget(
            Paragraph::new("No previous runs for this task.").style(ui.muted_style()),
            list_area,
        );
    } else {
        let ellipsis = if ui.glyphs().is_ascii() { "..." } else { "…" };
        let visible_runs = (list_area.height as usize / 2).max(1);
        let offset = panel
            .selected_run
            .saturating_sub(visible_runs.saturating_sub(1));
        let summary_width = list_area.width.saturating_sub(3) as usize;
        let mut lines = Vec::new();
        for (index, run) in panel
            .history
            .iter()
            .enumerate()
            .skip(offset)
            .take(visible_runs)
        {
            let (glyph, style) = match run.status {
                crate::domain::agent_run::AgentRunStatus::Finished => {
                    (ui.glyphs().success, ui.success_style())
                }
                crate::domain::agent_run::AgentRunStatus::Failed => {
                    (ui.glyphs().error, ui.danger_style())
                }
                crate::domain::agent_run::AgentRunStatus::Cancelled => {
                    (ui.glyphs().warning, ui.warning_style())
                }
                crate::domain::agent_run::AgentRunStatus::Running => {
                    (ui.spinner_glyph(), ui.accent_style())
                }
            };
            let selected = index == panel.selected_run;
            let row_style = if selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            let model = run
                .model
                .as_deref()
                .filter(|model| !model.is_empty())
                .map(|model| format!(" · {model}"))
                .unwrap_or_default();
            let worktree = run.workspace.as_ref().map_or_else(
                || " · no worktree".to_string(),
                |workspace| format!(" · worktree {}", workspace.state.as_str()),
            );
            lines.push(
                Line::from(vec![
                    Span::styled(format!(" {glyph} "), style),
                    Span::raw(format!(
                        "{} · {} · {}{model}{worktree}",
                        run.agent_profile,
                        run.status.label(),
                        run.started_at
                    )),
                ])
                .style(row_style),
            );
            let summary = run.summary.as_deref().unwrap_or("no summary");
            let summary = shorten(summary, summary_width, ellipsis);
            let summary_style = if selected {
                ui.muted_style().add_modifier(Modifier::REVERSED)
            } else {
                ui.muted_style()
            };
            lines.push(Line::styled(format!("   {summary}"), summary_style));
        }
        frame.render_widget(Paragraph::new(lines), list_area);
    }
    let hint = if selected_run_resumable(panel) {
        "↑↓ select · Enter open · r reopen · E editor · c clean up · Esc close"
    } else {
        "↑↓ select · Enter open · E editor · c clean up · Esc close"
    };
    frame.render_widget(
        Paragraph::new(hint)
            .style(ui.muted_style())
            .alignment(Alignment::Center),
        chunks[1],
    );
}

/// Whether the selected history row can be reopened from the UI: a terminal
/// run with a real ACP session that still keeps its worktree.
fn selected_run_resumable(panel: &AgentPanelView<'_>) -> bool {
    let Some(run) = panel.history.get(panel.selected_run) else {
        return false;
    };
    run.status.is_terminal()
        && !run.session_id.trim().is_empty()
        && run.session_id != crate::application::runs::UNSTARTED_SESSION
        && run.workspace.as_ref().is_some_and(|workspace| {
            workspace.state == crate::domain::agent_run::CleanupState::Retained
        })
}

fn workspace_context(workspace: &RunWorkspace) -> String {
    format!(" · {} ({})", workspace.branch, workspace.state.as_str())
}

fn usage_label(usage: Option<&Usage>) -> String {
    usage
        .filter(|usage| usage.used > 0)
        .map(|usage| {
            format!(
                " · {}/{} tokens",
                format_tokens(usage.used),
                format_tokens(usage.size)
            )
        })
        .unwrap_or_default()
}

fn format_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        return tokens.to_string();
    }
    let (scaled, suffix) = if tokens < 1_000_000 {
        (tokens as f64 / 1_000.0, "k")
    } else {
        (tokens as f64 / 1_000_000.0, "M")
    };
    let value = format!("{scaled:.1}");
    let trimmed = value.trim_end_matches('0').trim_end_matches('.');
    format!("{trimmed}{suffix}")
}

/// Renders the question asked before closing a waiting session to start
/// another task. It floats over the current screen and takes `y` or any other
/// key as the answer.
pub fn render_confirmation(frame: &mut Frame, area: Rect, text: &str, ui: &UiContext) {
    let popup_area = centered_rect(68, 5, area);
    let inner = render_popup_scaffold(frame, popup_area, "Start another task", ui);
    frame.render_widget(
        Paragraph::new(text)
            .style(ui.text_style())
            .wrap(Wrap { trim: true }),
        inner,
    );
}

pub fn render_picker(
    frame: &mut Frame,
    area: Rect,
    agents: &[String],
    selected: usize,
    ui: &UiContext,
) {
    let height = (agents.len() as u16).max(1) + 5;
    let popup_area = centered_rect(52, height.min(area.height), area);
    let inner = render_popup_scaffold(frame, popup_area, "Send task to agent", ui);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);

    if agents.is_empty() {
        frame.render_widget(
            Paragraph::new("No agent profiles are configured. Run pmp agents setup.")
                .alignment(Alignment::Center),
            chunks[0],
        );
    } else {
        let lines: Vec<Line> = agents
            .iter()
            .enumerate()
            .map(|(index, agent)| {
                let style = if index == selected {
                    Style::default().add_modifier(Modifier::REVERSED)
                } else {
                    Style::default()
                };
                Line::styled(agent.clone(), style)
            })
            .collect();
        frame.render_widget(Paragraph::new(lines), chunks[0]);
    }

    frame.render_widget(
        Paragraph::new("↑ ↓ choose  Enter start  Esc cancel")
            .style(ui.muted_style())
            .alignment(Alignment::Center),
        chunks[1],
    );
}

/// Renders the model picker shown before the first prompt when the agent
/// announced selectable models. Deliberately mirrors the profile picker.
pub fn render_model_picker(
    frame: &mut Frame,
    area: Rect,
    agent: &str,
    task_id: Option<i64>,
    choices: &[crate::acp::ModelChoice],
    selected: usize,
    ui: &UiContext,
) {
    let height = (choices.len() as u16).max(1) + 7;
    let popup_area = centered_rect(64, height.min(area.height), area);
    let inner = render_popup_scaffold(frame, popup_area, "Choose a model", ui);
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(1),
        ])
        .split(inner);

    let subject = task_id.map_or_else(
        || "the form assistant".to_string(),
        |task_id| format!("task #{task_id}"),
    );
    frame.render_widget(
        Paragraph::new(format!(
            "{agent} will run {subject} with the model you choose. \
             The agent default keeps its current configuration."
        ))
        .style(ui.muted_style())
        .wrap(Wrap { trim: true }),
        chunks[0],
    );
    let lines: Vec<Line> = choices
        .iter()
        .enumerate()
        .map(|(index, choice)| {
            let style = if index == selected {
                Style::default().add_modifier(Modifier::REVERSED)
            } else {
                Style::default()
            };
            let description = choice
                .description
                .as_deref()
                .map(|description| format!(" — {description}"))
                .unwrap_or_default();
            Line::styled(format!("{}{description}", choice.label), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), chunks[1]);
    frame.render_widget(
        Paragraph::new("↑ ↓ choose  Enter send  Esc cancel")
            .style(ui.muted_style())
            .alignment(Alignment::Center),
        chunks[2],
    );
}

/// The labels of the permission dialog, in choice order.
pub const PERMISSION_CHOICES: [&str; 3] = ["Allow once", "Allow always for this project", "Deny"];

/// What the permission dialog shows for the request at the front of the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionDialog<'a> {
    pub agent: &'a str,
    pub task_id: i64,
    /// What the agent wants to do, in its own words.
    pub title: &'a str,
    pub tool_kind: &'a str,
    /// Highlighted choice, an index into [`PERMISSION_CHOICES`].
    pub selected: usize,
    /// Requests waiting behind this one, this one excluded.
    pub waiting: usize,
}

/// Modal asking the user to allow or deny an agent's permission request.
pub fn render_permission(
    frame: &mut Frame,
    area: Rect,
    dialog: &PermissionDialog<'_>,
    ui: &UiContext,
) {
    let popup_area = centered_rect(66, 11, area);
    let inner = render_popup_scaffold(frame, popup_area, "Agent permission", ui);
    let mut lines = vec![
        Line::from(format!(
            "{} on task #{} asks permission to:",
            dialog.agent, dialog.task_id
        )),
        Line::styled(
            dialog.title.to_string(),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Line::styled(format!("kind: {}", dialog.tool_kind), ui.muted_style()),
        Line::raw(""),
    ];
    for (index, label) in PERMISSION_CHOICES.iter().enumerate() {
        let style = if index == dialog.selected {
            Style::default().add_modifier(Modifier::REVERSED)
        } else {
            Style::default()
        };
        lines.push(Line::styled(format!(" {label} "), style));
    }
    frame.render_widget(Paragraph::new(lines), inner);

    let footer_area = Rect {
        y: popup_area.y + popup_area.height.saturating_sub(2),
        height: 1,
        ..popup_area
    };
    let more = if dialog.waiting > 0 {
        format!("  (+{} waiting)", dialog.waiting)
    } else {
        String::new()
    };
    frame.render_widget(
        Paragraph::new(format!("↑ ↓ choose  Enter confirm  o/a/d  Esc deny{more}"))
            .style(ui.muted_style())
            .alignment(Alignment::Center),
        footer_area,
    );
}

#[cfg(test)]
mod tests {
    use ratatui::{Terminal, backend::TestBackend};

    use crate::screens::test_utils::buffer_to_string;

    use super::*;

    fn render_permission_text(dialog: &PermissionDialog<'_>) -> String {
        let backend = TestBackend::new(80, 14);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_permission(frame, frame.area(), dialog, &UiContext::default()))
            .unwrap();
        buffer_to_string(terminal.backend().buffer())
    }

    #[test]
    fn permission_dialog_shows_the_request_the_choices_and_the_queue() {
        let text = render_permission_text(&PermissionDialog {
            agent: "claude",
            task_id: 206,
            title: "Run cargo test",
            tool_kind: "execute",
            selected: 0,
            waiting: 2,
        });
        assert!(text.contains("claude on task #206"), "{text}");
        assert!(text.contains("Run cargo test"), "{text}");
        assert!(text.contains("kind: execute"), "{text}");
        assert!(text.contains("Allow once"), "{text}");
        assert!(text.contains("Allow always for this project"), "{text}");
        assert!(text.contains("Deny"), "{text}");
        assert!(text.contains("(+2 waiting)"), "{text}");
    }

    fn render_status_text(status: &AgentStatus<'_>) -> String {
        let backend = TestBackend::new(80, 4);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_status(frame, frame.area(), status, &UiContext::default()))
            .unwrap();
        buffer_to_string(terminal.backend().buffer())
    }

    fn status<'a>(state: AgentRunState) -> AgentStatus<'a> {
        AgentStatus {
            agent: "claude",
            task_id: 205,
            task_name: "Send a task to an agent",
            state,
            usage: None,
            model: Some("sonnet"),
            idle: None,
        }
    }

    #[test]
    fn running_strip_shows_the_profile_task_progress_and_cancel_hint() {
        let text = render_status_text(&status(AgentRunState::Running));
        assert!(text.contains("claude"), "{text}");
        assert!(text.contains("#205 Send a task to an agent"), "{text}");
        assert!(text.contains("running"), "{text}");
        assert!(text.contains("sonnet"), "{text}");
        assert!(text.contains("a details"), "{text}");
        assert!(text.contains("Ctrl+x cancel"), "{text}");
        assert!(
            !text.contains("update"),
            "no update counter fallback: {text}"
        );
    }

    #[test]
    fn strip_shows_context_tokens_when_the_agent_reports_usage() {
        let usage = Usage {
            used: 12_300,
            size: 200_000,
            cost: None,
        };
        let mut status = status(AgentRunState::Running);
        status.usage = Some(&usage);
        let text = render_status_text(&status);
        assert!(text.contains("12.3k/200k tokens"), "{text}");
        assert!(!text.contains("update"), "{text}");
    }

    #[test]
    fn token_counts_use_compact_k_and_m_units() {
        assert_eq!(format_tokens(0), "0");
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(1_000), "1k");
        assert_eq!(format_tokens(12_300), "12.3k");
        assert_eq!(format_tokens(200_000), "200k");
        assert_eq!(format_tokens(1_000_000), "1M");
        assert_eq!(format_tokens(1_500_000), "1.5M");
        assert_eq!(format_tokens(2_000_000), "2M");
    }

    #[test]
    fn usage_label_hides_zero_used_and_formats_megawindows() {
        assert_eq!(usage_label(None), "");
        let pending = Usage {
            used: 0,
            size: 1_000_000,
            cost: None,
        };
        assert_eq!(usage_label(Some(&pending)), "");

        let reported = Usage {
            used: 12_300,
            size: 1_000_000,
            cost: None,
        };
        assert_eq!(usage_label(Some(&reported)), " · 12.3k/1M tokens");
    }

    #[test]
    fn starting_strip_waits_and_cancelling_strip_reports_the_stop() {
        let starting = render_status_text(&status(AgentRunState::Starting));
        assert!(starting.contains("starting"), "{starting}");
        assert!(starting.contains("please wait"), "{starting}");

        let cancelling = render_status_text(&status(AgentRunState::Cancelling));
        assert!(cancelling.contains("cancelling"), "{cancelling}");
        assert!(cancelling.contains("stopping"), "{cancelling}");
    }

    fn render_panel_text(
        panel: &AgentPanelView<'_>,
        width: u16,
        height: u16,
        ui: &UiContext,
    ) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_panel(frame, frame.area(), panel, ui))
            .unwrap();
        buffer_to_string(terminal.backend().buffer())
    }

    fn history_run(
        profile: &str,
        status: crate::domain::agent_run::AgentRunStatus,
        summary: &str,
    ) -> crate::domain::agent_run::AgentRun {
        crate::domain::agent_run::AgentRun {
            id: Some(1),
            task_id: 208,
            agent_profile: profile.to_string(),
            session_id: "sess-1".to_string(),
            status,
            started_at: "2026-11-29 10:00:00".to_string(),
            finished_at: Some("2026-11-29 10:01:00".to_string()),
            stop_reason: Some("end_turn".to_string()),
            summary: Some(summary.to_string()),
            transcript_path: Some("/data/pmp/runs/1.jsonl".to_string()),
            model: Some("sonnet".to_string()),
            workspace: None,
        }
    }

    #[test]
    fn panel_snapshot_with_a_live_session() {
        let output = "Reading the current agent state.\n\
                      Adding the plan and tool sections.\n\
                      Running the rendering tests.\n\
                      All green.";
        let history = vec![history_run(
            "claude",
            crate::domain::agent_run::AgentRunStatus::Finished,
            "Agent run finished with claude (end_turn).",
        )];
        let messages = vec![
            Message {
                actor: Actor::Pmp,
                kind: MessageKind::Message,
                text: "Implement C18 with tests and notes.".to_string(),
            },
            Message {
                actor: Actor::Agent,
                kind: MessageKind::Message,
                text: output.to_string(),
            },
        ];
        let workspace = RunWorkspace {
            repository_path: "/repo/alpha".to_string(),
            path: "/data/worktrees/42".to_string(),
            branch: "pmp/task-208-run-42".to_string(),
            base_commit: "abcdef1234567890".to_string(),
            state: crate::domain::agent_run::CleanupState::Active,
        };
        let usage = Usage {
            used: 12_300,
            size: 200_000,
            cost: None,
        };
        let active = ActiveSession {
            agent: "claude",
            state: AgentRunState::Running,
            run_id: Some(42),
            workspace: Some(&workspace),
            usage: Some(&usage),
            model: Some("sonnet"),
            closed: false,
            turn: 1,
            queued: 0,
            output,
            messages: &messages,
            idle: None,
        };
        let panel = AgentPanelView {
            task_id: 208,
            task_name: "Persistir historial de ejecuciones",
            active: Some(active),
            history: &history,
            selected_run: 0,
            transcript: None,
            follow_up: None,
            cleanup: None,
            awaiting_review: false,
            show_live: true,
            history_open: false,
            scroll: 0,
            show_thinking: false,
        };

        insta::assert_snapshot!(render_panel_text(&panel, 90, 28, &UiContext::default()));
    }

    fn agent_transcript(text: &str) -> String {
        serde_json::to_string(&crate::acp::SessionUpdateNotification {
            session_id: crate::acp::SessionId::new("sess-1"),
            update: crate::acp::SessionUpdate::AgentMessageChunk {
                content: crate::acp::ContentBlock::text(text),
                message_id: None,
            },
        })
        .unwrap()
    }

    #[test]
    fn panel_snapshot_without_a_live_session() {
        let history = vec![
            history_run(
                "claude",
                crate::domain::agent_run::AgentRunStatus::Finished,
                "Agent run finished with claude (end_turn).",
            ),
            history_run(
                "codex",
                crate::domain::agent_run::AgentRunStatus::Failed,
                "Agent run failed with codex: the agent exited.",
            ),
        ];
        let panel = AgentPanelView {
            task_id: 208,
            task_name: "Persistir historial de ejecuciones",
            active: None,
            history: &history,
            selected_run: 0,
            transcript: Some(&agent_transcript("Implemented the panel.\nAll tests pass.")),
            follow_up: None,
            cleanup: None,
            awaiting_review: false,
            show_live: false,
            history_open: false,
            scroll: 0,
            show_thinking: false,
        };

        insta::assert_snapshot!(render_panel_text(&panel, 90, 24, &UiContext::default()));
    }

    #[test]
    fn history_overlay_lists_every_run_and_marks_the_selected_one() {
        let mut history = vec![
            history_run(
                "claude",
                crate::domain::agent_run::AgentRunStatus::Finished,
                "Agent run finished with claude (end_turn).",
            ),
            history_run(
                "codex",
                crate::domain::agent_run::AgentRunStatus::Failed,
                "Agent run failed with codex: the agent exited.",
            ),
        ];
        history[1].workspace = Some(RunWorkspace {
            repository_path: "/repo/alpha".to_string(),
            path: "/data/worktrees/1".to_string(),
            branch: "pmp/task-208-run-1".to_string(),
            base_commit: "abcdef1234567890".to_string(),
            state: crate::domain::agent_run::CleanupState::Retained,
        });
        let panel = AgentPanelView {
            task_id: 208,
            task_name: "Persistir historial de ejecuciones",
            active: None,
            history: &history,
            selected_run: 1,
            transcript: Some(&agent_transcript("partial output")),
            follow_up: None,
            cleanup: None,
            awaiting_review: false,
            show_live: false,
            history_open: true,
            scroll: 0,
            show_thinking: false,
        };

        insta::assert_snapshot!(render_panel_text(&panel, 90, 24, &UiContext::default()));
    }

    #[test]
    fn output_follows_the_tail_by_default() {
        let output = (1..=30)
            .map(|line| format!("line{line:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let history = Vec::new();
        let messages = vec![Message {
            actor: Actor::Agent,
            kind: MessageKind::Message,
            text: output.clone(),
        }];
        let active = ActiveSession {
            agent: "claude",
            state: AgentRunState::Running,
            run_id: None,
            workspace: None,
            usage: None,
            model: None,
            closed: false,
            turn: 1,
            queued: 0,
            output: &output,
            messages: &messages,
            idle: None,
        };
        let panel = AgentPanelView {
            task_id: 208,
            task_name: "Task",
            active: Some(active),
            history: &history,
            selected_run: 0,
            transcript: None,
            follow_up: None,
            cleanup: None,
            awaiting_review: false,
            show_live: true,
            history_open: false,
            scroll: 0,
            show_thinking: false,
        };
        let text = render_panel_text(&panel, 90, 20, &UiContext::default());

        assert!(!text.contains("line01"), "{text}");
        assert!(text.contains("line30"), "{text}");
    }

    #[test]
    fn output_wraps_long_lines_to_the_panel_width() {
        let output = "Q".repeat(120);
        let history = Vec::new();
        let messages = vec![Message {
            actor: Actor::Agent,
            kind: MessageKind::Message,
            text: output.clone(),
        }];
        let active = ActiveSession {
            agent: "claude",
            state: AgentRunState::Running,
            run_id: None,
            workspace: None,
            usage: None,
            model: None,
            closed: false,
            turn: 1,
            queued: 0,
            output: &output,
            messages: &messages,
            idle: None,
        };
        let panel = AgentPanelView {
            task_id: 208,
            task_name: "Task",
            active: Some(active),
            history: &history,
            selected_run: 0,
            transcript: None,
            follow_up: None,
            cleanup: None,
            awaiting_review: false,
            show_live: true,
            history_open: false,
            scroll: 0,
            show_thinking: false,
        };
        let text = render_panel_text(&panel, 60, 20, &UiContext::default());

        assert_eq!(text.matches('Q').count(), 120, "{text}");
        let rows: Vec<&str> = text.lines().filter(|line| line.contains('Q')).collect();
        assert!(rows.len() > 1, "the long line must be wrapped: {text}");
    }

    fn thought(text: &str) -> Message {
        Message {
            actor: Actor::Agent,
            kind: MessageKind::Thought,
            text: text.to_string(),
        }
    }

    fn answer(text: &str) -> Message {
        Message {
            actor: Actor::Agent,
            kind: MessageKind::Message,
            text: text.to_string(),
        }
    }

    fn output_panel<'a>(messages: &'a [Message], show_thinking: bool) -> AgentPanelView<'a> {
        AgentPanelView {
            task_id: 282,
            task_name: "Hide the thinking",
            active: Some(ActiveSession {
                agent: "claude",
                state: AgentRunState::Running,
                run_id: None,
                workspace: None,
                usage: None,
                model: None,
                closed: false,
                turn: 1,
                queued: 0,
                output: "",
                messages,
                idle: None,
            }),
            history: &[],
            selected_run: 0,
            transcript: None,
            follow_up: None,
            cleanup: None,
            awaiting_review: false,
            show_live: true,
            history_open: false,
            scroll: 0,
            show_thinking,
        }
    }

    #[test]
    fn output_hides_thinking_by_default_and_counts_the_hidden_blocks() {
        let messages = vec![
            thought("The tests come first."),
            answer("Working on the toggle."),
            thought("Now the docs."),
        ];
        let text = render_panel_text(
            &output_panel(&messages, false),
            90,
            24,
            &UiContext::default(),
        );

        assert!(text.contains("Working on the toggle."), "{text}");
        assert!(!text.contains("The tests come first."), "{text}");
        assert!(!text.contains("Now the docs."), "{text}");
        assert!(!text.contains("AGENT · THINKING"), "{text}");
        assert!(
            text.contains("2 thinking blocks hidden · t shows them"),
            "{text}"
        );
        assert!(text.contains("t thinking"), "{text}");
    }

    #[test]
    fn toggling_thinking_reveals_the_blocks_and_updates_the_hint() {
        let messages = vec![
            thought("The tests come first."),
            answer("Working on the toggle."),
        ];
        let text = render_panel_text(
            &output_panel(&messages, true),
            90,
            24,
            &UiContext::default(),
        );

        assert!(text.contains("AGENT · THINKING"), "{text}");
        assert!(text.contains("The tests come first."), "{text}");
        assert!(text.contains("Working on the toggle."), "{text}");
        assert!(text.contains("t hide thinking"), "{text}");
        assert!(!text.contains("hidden"), "{text}");
    }

    #[test]
    fn only_hidden_thinking_shows_a_placeholder_instead_of_an_empty_view() {
        let messages = vec![thought("Still reasoning.")];
        let text = render_panel_text(
            &output_panel(&messages, false),
            90,
            24,
            &UiContext::default(),
        );

        assert!(
            text.contains("Agent is thinking… Press t to show it"),
            "{text}"
        );
        assert!(text.contains("1 hidden block"), "{text}");
        assert!(!text.contains("Still reasoning."), "{text}");
    }

    #[test]
    fn visible_brief_and_prompt_keep_the_thinking_placeholder() {
        let messages = vec![
            Message {
                actor: Actor::Pmp,
                kind: MessageKind::Message,
                text: "Implement the task.".to_string(),
            },
            Message {
                actor: Actor::User,
                kind: MessageKind::Message,
                text: "Please continue.".to_string(),
            },
            thought("Still reasoning."),
        ];
        let text = render_panel_text(
            &output_panel(&messages, false),
            90,
            24,
            &UiContext::default(),
        );

        assert!(text.contains("Implement the task."), "{text}");
        assert!(text.contains("Please continue."), "{text}");
        assert!(text.contains("1 thinking block hidden"), "{text}");
        assert!(
            text.contains("Agent is thinking… Press t to show it"),
            "{text}"
        );
        assert!(!text.contains("Still reasoning."), "{text}");

        let shown = render_panel_text(
            &output_panel(&messages, true),
            90,
            24,
            &UiContext::default(),
        );
        assert!(shown.contains("Still reasoning."), "{shown}");
        assert!(!shown.contains("Agent is thinking"), "{shown}");
    }

    #[test]
    fn thinking_placeholder_disappears_when_an_answer_or_the_turn_arrives() {
        let mut messages = vec![
            Message {
                actor: Actor::Pmp,
                kind: MessageKind::Message,
                text: "Implement the task.".to_string(),
            },
            thought("Streaming thought."),
        ];
        let streaming = render_panel_text(
            &output_panel(&messages, false),
            90,
            24,
            &UiContext::default(),
        );
        assert!(streaming.contains("Agent is thinking"), "{streaming}");

        messages.push(answer("Here is the answer."));
        let answered = render_panel_text(
            &output_panel(&messages, false),
            90,
            24,
            &UiContext::default(),
        );
        assert!(answered.contains("Here is the answer."), "{answered}");
        assert!(!answered.contains("Agent is thinking"), "{answered}");

        messages.pop();
        let mut finished_panel = output_panel(&messages, false);
        finished_panel.active.as_mut().unwrap().state = AgentRunState::WaitingReply;
        let finished = render_panel_text(&finished_panel, 90, 24, &UiContext::default());
        assert!(finished.contains("Implement the task."), "{finished}");
        assert!(!finished.contains("Agent is thinking"), "{finished}");
    }

    #[test]
    fn saved_transcripts_hide_the_thinking_too() {
        let thought_line = serde_json::to_string(&crate::acp::SessionUpdateNotification {
            session_id: crate::acp::SessionId::new("sess-1"),
            update: crate::acp::SessionUpdate::AgentThoughtChunk {
                content: crate::acp::ContentBlock::text("Internal reasoning."),
                message_id: None,
            },
        })
        .unwrap();
        let jsonl = format!("{thought_line}\n{}", agent_transcript("Done."));
        let history = vec![history_run(
            "claude",
            crate::domain::agent_run::AgentRunStatus::Finished,
            "done",
        )];
        let mut panel = output_panel(&[], false);
        panel.active = None;
        panel.show_live = false;
        panel.history = &history;
        panel.transcript = Some(&jsonl);

        let hidden = render_panel_text(&panel, 90, 24, &UiContext::default());
        assert!(hidden.contains("Done."), "{hidden}");
        assert!(!hidden.contains("Internal reasoning."), "{hidden}");
        assert!(hidden.contains("1 thinking block hidden"), "{hidden}");

        panel.show_thinking = true;
        let shown = render_panel_text(&panel, 90, 24, &UiContext::default());
        assert!(shown.contains("Internal reasoning."), "{shown}");
        assert!(shown.contains("AGENT · THINKING"), "{shown}");
    }

    #[test]
    fn saved_transcripts_show_the_thinking_placeholder_until_visible_activity() {
        let prompt_line = serde_json::to_string(&crate::acp::SessionUpdateNotification {
            session_id: crate::acp::SessionId::new("sess-1"),
            update: crate::acp::SessionUpdate::UserMessageChunk {
                content: crate::acp::ContentBlock::text("Please continue."),
                message_id: None,
            },
        })
        .unwrap();
        let thought_line = serde_json::to_string(&crate::acp::SessionUpdateNotification {
            session_id: crate::acp::SessionId::new("sess-1"),
            update: crate::acp::SessionUpdate::AgentThoughtChunk {
                content: crate::acp::ContentBlock::text("Internal reasoning."),
                message_id: None,
            },
        })
        .unwrap();
        let tool_line = serde_json::to_string(&crate::acp::SessionUpdateNotification {
            session_id: crate::acp::SessionId::new("sess-1"),
            update: crate::acp::SessionUpdate::ToolCall {
                tool_call_id: "call-1".to_string(),
                title: Some("Run cargo test".to_string()),
                kind: None,
                status: None,
                content: Vec::new(),
                locations: Vec::new(),
                raw_input: None,
            },
        })
        .unwrap();
        let thinking_jsonl = format!("{prompt_line}\n{thought_line}");
        let tool_jsonl = format!("{thinking_jsonl}\n{tool_line}");
        let history = vec![history_run(
            "claude",
            crate::domain::agent_run::AgentRunStatus::Finished,
            "done",
        )];
        let mut panel = output_panel(&[], false);
        panel.active = None;
        panel.show_live = false;
        panel.history = &history;
        panel.transcript = Some(&thinking_jsonl);

        let thinking = render_panel_text(&panel, 90, 24, &UiContext::default());
        assert!(thinking.contains("Please continue."), "{thinking}");
        assert!(thinking.contains("1 thinking block hidden"), "{thinking}");
        assert!(
            thinking.contains("Agent is thinking… Press t to show it"),
            "{thinking}"
        );
        assert!(!thinking.contains("Internal reasoning."), "{thinking}");

        panel.transcript = Some(&tool_jsonl);
        let tool = render_panel_text(&panel, 90, 24, &UiContext::default());
        assert!(tool.contains("Please continue."), "{tool}");
        assert!(!tool.contains("Agent is thinking"), "{tool}");
        assert!(tool.contains("1 thinking block hidden"), "{tool}");
    }

    #[test]
    fn the_tail_follows_the_filtered_text() {
        let long_thought = (1..=30)
            .map(|line| format!("thought{line:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let messages = vec![answer("The answer."), thought(&long_thought)];

        let hidden = render_panel_text(
            &output_panel(&messages, false),
            90,
            20,
            &UiContext::default(),
        );
        assert!(hidden.contains("The answer."), "{hidden}");
        assert!(!hidden.contains("thought30"), "{hidden}");

        // With the thinking visible its 30 lines push the answer out of the
        // tail: the scroll math runs on the filtered text, not the raw one.
        let shown = render_panel_text(
            &output_panel(&messages, true),
            90,
            20,
            &UiContext::default(),
        );
        assert!(shown.contains("thought30"), "{shown}");
        assert!(!shown.contains("The answer."), "{shown}");
    }

    #[test]
    fn panel_distinguishes_every_participant_without_color() {
        let messages = vec![
            Message {
                actor: Actor::Agent,
                kind: MessageKind::Message,
                text: "Reading the task.".to_string(),
            },
            Message {
                actor: Actor::Agent,
                kind: MessageKind::Thought,
                text: "The tests come first.".to_string(),
            },
            Message {
                actor: Actor::User,
                kind: MessageKind::Message,
                text: "Also update the docs.".to_string(),
            },
            Message {
                actor: Actor::Pmp,
                kind: MessageKind::Message,
                text: (1..=12)
                    .map(|line| format!("brief line {line}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            },
            Message {
                actor: Actor::System,
                kind: MessageKind::Event,
                text: "turn 2 finished (end_turn)".to_string(),
            },
        ];
        let output = String::new();
        let active = ActiveSession {
            agent: "claude",
            state: AgentRunState::WaitingReply,
            run_id: None,
            workspace: None,
            usage: None,
            model: None,
            closed: false,
            turn: 2,
            queued: 0,
            output: &output,
            messages: &messages,
            idle: None,
        };
        let panel = AgentPanelView {
            task_id: 208,
            task_name: "Task",
            active: Some(active),
            history: &[],
            selected_run: 0,
            transcript: None,
            follow_up: None,
            cleanup: None,
            awaiting_review: false,
            show_live: true,
            history_open: false,
            scroll: 0,
            show_thinking: true,
        };
        let ui = UiContext::default()
            .with_theme(crate::screens::components::theme::Theme::new(None, true))
            .with_glyphs(crate::screens::components::glyphs::Glyphs::ascii());
        let text = render_panel_text(&panel, 100, 50, &ui);

        assert!(text.contains("AGENT"), "{text}");
        assert!(text.contains("AGENT · THINKING"), "{text}");
        assert!(text.contains("YOU"), "{text}");
        assert!(text.contains("PMP"), "{text}");
        assert!(text.contains("SYSTEM"), "{text}");
        assert!(text.contains("brief line 1"), "{text}");
        assert!(text.contains("... (6 more lines)"), "{text}");
        assert!(!text.contains("brief line 7"), "{text}");
        assert!(text.contains("Also update the docs."), "{text}");
        assert!(text.contains("turn 2 finished"), "{text}");
    }

    #[test]
    fn panel_uses_the_ascii_glyphs_and_marks_scrolled_output() {
        let output = (1..=30)
            .map(|line| format!("line{line:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let history = vec![history_run(
            "claude",
            crate::domain::agent_run::AgentRunStatus::Finished,
            "done",
        )];
        let messages = vec![Message {
            actor: Actor::Agent,
            kind: MessageKind::Message,
            text: output.clone(),
        }];
        let active = ActiveSession {
            agent: "claude",
            state: AgentRunState::Running,
            run_id: None,
            workspace: None,
            usage: None,
            model: None,
            closed: false,
            turn: 1,
            queued: 0,
            output: &output,
            messages: &messages,
            idle: None,
        };
        let panel = AgentPanelView {
            task_id: 208,
            task_name: "Task",
            active: Some(active),
            history: &history,
            selected_run: 0,
            transcript: None,
            follow_up: None,
            cleanup: None,
            awaiting_review: false,
            show_live: true,
            history_open: false,
            scroll: 3,
            show_thinking: false,
        };
        let ui = UiContext::default()
            .with_glyphs(crate::screens::components::glyphs::Glyphs::ascii())
            .with_reduced_motion(true);
        let text = render_panel_text(&panel, 90, 24, &ui);

        assert!(text.contains("Esc back"), "{text}");
        assert!(text.contains("End follow"), "{text}");
        assert!(
            text.contains("* run pending · claude"),
            "spinner is ASCII: {text}"
        );
        assert!(!text.contains('✔'), "{text}");
        assert!(!text.contains('…'), "{text}");
        // Scrolled three rows up from the tail: the newest lines disappear.
        assert!(!text.contains("line01"), "{text}");
        assert!(text.contains("line12"), "{text}");
        assert!(text.contains("line20"), "{text}");
        assert!(!text.contains("line30"), "{text}");
    }

    #[test]
    fn chat_has_no_tabs_and_no_update_counter_in_its_footer() {
        let messages = vec![answer("hello")];
        let text = render_panel_text(
            &output_panel(&messages, false),
            90,
            20,
            &UiContext::default(),
        );
        for forbidden in [
            "Output",
            "Plan",
            "Tools",
            "History",
            "Tab switch",
            "1-4 tab",
            "updates",
        ] {
            assert!(!text.contains(forbidden), "{forbidden} found in:\n{text}");
        }
        assert!(text.contains("h history"), "{text}");
    }

    fn model_choices() -> Vec<crate::acp::ModelChoice> {
        vec![
            crate::acp::ModelChoice {
                value: None,
                label: "Agent default (sonnet)".to_string(),
                description: None,
            },
            crate::acp::ModelChoice {
                value: Some("sonnet".to_string()),
                label: "Sonnet".to_string(),
                description: None,
            },
            crate::acp::ModelChoice {
                value: Some("opus".to_string()),
                label: "Opus".to_string(),
                description: Some("Most capable".to_string()),
            },
        ]
    }

    #[test]
    fn model_picker_lists_the_agent_default_and_every_value() {
        let backend = TestBackend::new(80, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        let choices = model_choices();
        terminal
            .draw(|frame| {
                render_model_picker(
                    frame,
                    frame.area(),
                    "claude",
                    Some(257),
                    &choices,
                    2,
                    &UiContext::default(),
                )
            })
            .unwrap();
        let text = buffer_to_string(terminal.backend().buffer());
        assert!(text.contains("Choose a model"), "{text}");
        assert!(text.contains("claude"), "{text}");
        assert!(text.contains("Agent default (sonnet)"), "{text}");
        assert!(text.contains("Sonnet"), "{text}");
        assert!(text.contains("Opus"), "{text}");
        assert!(text.contains("Most capable"), "{text}");
        assert!(text.contains("Enter send"), "{text}");
    }

    #[test]
    fn choosing_model_strip_asks_for_a_model_and_names_it_once_known() {
        let mut status = status(AgentRunState::ChoosingModel);
        status.model = Some("opus");
        let text = render_status_text(&status);
        assert!(text.contains("choosing model"), "{text}");
        assert!(text.contains("choose a model"), "{text}");
        assert!(text.contains("opus"), "{text}");
    }

    #[test]
    fn picker_lists_every_profile_with_the_selected_one_reversed() {
        let backend = TestBackend::new(60, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                render_picker(
                    frame,
                    frame.area(),
                    &["claude".to_string(), "gemini".to_string()],
                    1,
                    &UiContext::default(),
                )
            })
            .unwrap();
        let text = buffer_to_string(terminal.backend().buffer());
        assert!(text.contains("Send task to agent"), "{text}");
        assert!(text.contains("claude"), "{text}");
        assert!(text.contains("gemini"), "{text}");
        assert!(text.contains("Enter start"), "{text}");
    }

    #[test]
    fn historical_panel_shows_the_reopen_hint_only_for_a_resumable_run() {
        let mut run = history_run(
            "claude",
            crate::domain::agent_run::AgentRunStatus::Finished,
            "Agent run finished with claude (end_turn).",
        );
        run.workspace = Some(RunWorkspace {
            repository_path: "/repo/alpha".to_string(),
            path: "/data/worktrees/1".to_string(),
            branch: "pmp/task-208-run-1".to_string(),
            base_commit: "abcdef1234567890".to_string(),
            state: crate::domain::agent_run::CleanupState::Retained,
        });
        let history = vec![run];
        let panel = AgentPanelView {
            task_id: 208,
            task_name: "Task",
            active: None,
            history: &history,
            selected_run: 0,
            transcript: Some(""),
            follow_up: None,
            cleanup: None,
            awaiting_review: false,
            show_live: false,
            history_open: false,
            scroll: 0,
            show_thinking: false,
        };
        let text = render_panel_text(&panel, 100, 24, &UiContext::default());
        assert!(text.contains("r reopen"), "{text}");

        let mut removed = history.clone();
        removed[0].workspace.as_mut().unwrap().state =
            crate::domain::agent_run::CleanupState::Removed;
        let panel = AgentPanelView {
            history: &removed,
            ..panel
        };
        let text = render_panel_text(&panel, 100, 24, &UiContext::default());
        assert!(!text.contains("r reopen"), "{text}");
    }

    #[test]
    fn resumed_panel_says_reopened_instead_of_turn_zero() {
        let messages = vec![Message {
            actor: Actor::Agent,
            kind: MessageKind::Message,
            text: "Replayed conversation.".to_string(),
        }];
        let active = ActiveSession {
            agent: "claude",
            state: AgentRunState::WaitingReply,
            run_id: Some(42),
            workspace: None,
            usage: None,
            model: Some("sonnet"),
            closed: false,
            turn: 0,
            queued: 0,
            output: "",
            messages: &messages,
            idle: None,
        };
        let panel = AgentPanelView {
            task_id: 208,
            task_name: "Task",
            active: Some(active),
            history: &[],
            selected_run: 0,
            transcript: None,
            show_live: true,
            history_open: false,
            scroll: 0,
            show_thinking: false,
            follow_up: Some(FollowUpView {
                text: "",
                cursor: 0,
                focused: false,
                queued: 0,
                turn: 0,
                idle: true,
            }),
            cleanup: None,
            awaiting_review: false,
        };
        let text = render_panel_text(&panel, 100, 24, &UiContext::default());
        assert!(text.contains("reopened"), "{text}");
        assert!(text.contains("follow-up"), "{text}");
        assert!(text.contains("starts turn 1"), "{text}");
        assert!(!text.contains("turn 0"), "{text}");
        assert!(text.contains("Replayed conversation."), "{text}");
    }
}

#[cfg(test)]
mod follow_up_tests {
    use ratatui::{Terminal, backend::TestBackend};

    use crate::screens::UiContext;
    use crate::screens::test_utils::buffer_to_string;

    use super::*;

    fn live_panel<'a>(output: &'a str, follow_up: Option<FollowUpView<'a>>) -> AgentPanelView<'a> {
        AgentPanelView {
            task_id: 256,
            task_name: "Multi-turn session",
            active: Some(ActiveSession {
                agent: "claude",
                state: AgentRunState::Running,
                run_id: None,
                workspace: None,
                usage: None,
                model: None,
                closed: false,
                turn: 2,
                queued: 1,
                output,
                messages: &[],
                idle: None,
            }),
            history: &[],
            selected_run: 0,
            transcript: None,
            show_live: true,
            history_open: false,
            scroll: 0,
            show_thinking: false,
            follow_up,
            cleanup: None,
            awaiting_review: false,
        }
    }

    #[test]
    fn tiny_terminals_do_not_panic_with_the_composer_focused() {
        let follow_up = FollowUpView {
            text: "a draft",
            cursor: 7,
            focused: true,
            queued: 2,
            turn: 3,
            idle: false,
        };
        let panel = live_panel("", Some(follow_up));
        let backend = TestBackend::new(20, 8);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_panel(frame, frame.area(), &panel, &UiContext::default()))
            .unwrap();
    }

    fn render(panel: &AgentPanelView<'_>) -> String {
        let backend = TestBackend::new(90, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_panel(frame, frame.area(), panel, &UiContext::default()))
            .unwrap();
        buffer_to_string(terminal.backend().buffer())
    }

    #[test]
    fn focused_box_queues_a_follow_up_and_shows_the_pending_count() {
        let text = render(&live_panel(
            "working",
            Some(FollowUpView {
                text: "add tests",
                cursor: 9,
                focused: true,
                queued: 1,
                turn: 2,
                idle: false,
            }),
        ));

        assert!(text.contains("[user] add tests"), "{text}");
        assert!(text.contains("Enter queue while the agent works"), "{text}");
        assert!(text.contains("Esc leave input"), "{text}");
        assert!(text.contains("turn 2"), "{text}");
        assert!(text.contains("1 queued"), "{text}");
    }

    #[test]
    fn idle_box_announces_the_next_turn_and_the_footer_invites_a_reply() {
        let text = render(&live_panel(
            "done",
            Some(FollowUpView {
                text: "",
                cursor: 0,
                focused: false,
                queued: 0,
                turn: 2,
                idle: true,
            }),
        ));

        assert!(text.contains("i reply"), "{text}");
        assert!(text.contains("Enter send (starts turn 3)"), "{text}");
    }

    #[test]
    fn the_idle_label_reports_the_countdown_and_every_pause_reason() {
        let idle =
            |enabled: bool, keep_open: bool, paused: bool, secs: Option<u64>| IdleCountdown {
                enabled,
                keep_open,
                paused,
                remaining: secs.map(std::time::Duration::from_secs),
            };
        assert_eq!(idle_label(None), None);
        assert_eq!(
            idle_label(Some(idle(false, false, false, None))).as_deref(),
            Some("auto-close off")
        );
        assert_eq!(
            idle_label(Some(idle(true, true, false, None))).as_deref(),
            Some("staying open")
        );
        assert_eq!(
            idle_label(Some(idle(true, false, true, Some(61)))).as_deref(),
            Some("auto-close paused · 1:01 left")
        );
        assert_eq!(
            idle_label(Some(idle(true, false, false, Some(61)))).as_deref(),
            Some("closes in 1:01")
        );
    }

    #[test]
    fn the_status_strip_shows_the_countdown_and_the_manual_close() {
        let status = AgentStatus {
            agent: "claude",
            task_id: 264,
            task_name: "Idle sessions",
            state: AgentRunState::WaitingReply,
            usage: None,
            model: None,
            idle: Some(IdleCountdown {
                enabled: true,
                keep_open: false,
                paused: false,
                remaining: Some(std::time::Duration::from_secs(61)),
            }),
        };
        let backend = TestBackend::new(120, 4);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_status(frame, frame.area(), &status, &UiContext::default()))
            .unwrap();
        let buffer: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(buffer.contains("closes in 1:01"), "{buffer}");
        assert!(buffer.contains("Ctrl+d close"), "{buffer}");
    }

    #[test]
    fn review_hint_appears_only_when_the_task_awaits_acceptance() {
        let idle_follow_up = FollowUpView {
            text: "",
            cursor: 0,
            focused: false,
            queued: 0,
            turn: 2,
            idle: true,
        };
        let mut panel = live_panel("done", Some(idle_follow_up));
        panel.active.as_mut().unwrap().state = AgentRunState::WaitingReply;
        panel.awaiting_review = true;
        let text = render(&panel);
        assert!(text.contains("y accept · done"), "{text}");

        panel.awaiting_review = false;
        let text = render(&panel);
        assert!(!text.contains("y accept"), "{text}");

        // The composer takes plain letters; the hint is not shown while focused.
        panel.awaiting_review = true;
        panel.follow_up = Some(FollowUpView {
            text: "y",
            cursor: 1,
            focused: true,
            queued: 0,
            turn: 2,
            idle: true,
        });
        let text = render(&panel);
        assert!(!text.contains("y accept"), "{text}");

        // The history overlay is another modality and does not show the hint.
        panel.awaiting_review = true;
        panel.follow_up = Some(idle_follow_up);
        panel.history_open = true;
        let text = render(&panel);
        assert!(!text.contains("y accept"), "{text}");
    }

    #[test]
    fn waiting_reply_strip_has_hints_but_no_streaming_fragment() {
        let usage = Usage {
            used: 900,
            size: 128_000,
            cost: None,
        };
        let status = AgentStatus {
            agent: "claude",
            task_id: 256,
            task_name: "Multi-turn session",
            state: AgentRunState::WaitingReply,
            usage: Some(&usage),
            model: None,
            idle: None,
        };
        let backend = TestBackend::new(80, 4);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_status(frame, frame.area(), &status, &UiContext::default()))
            .unwrap();
        let text = buffer_to_string(terminal.backend().buffer());

        assert!(text.contains("waiting reply"), "{text}");
        assert!(text.contains("i reply"), "{text}");
        assert!(text.contains("900/128k tokens"), "{text}");
        assert!(!text.contains("update"), "{text}");
    }
}
