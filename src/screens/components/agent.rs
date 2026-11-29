// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Status strip, session panel and profile picker for an ACP task run.
//!
//! The strip above the footer shows the live state while the user keeps
//! navigating; the panel adds the agent's plan, tool calls, scrollable output
//! and the persisted history of the selected task.

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::screens::UiContext;
use crate::screens::components::popup::{centered_rect, render_popup_scaffold};

/// Lifecycle of the run as the strip shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRunState {
    /// The agent process is starting and the session is not created yet.
    Starting,
    /// The prompt is running and updates are streaming.
    Running,
    /// `Ctrl+x` asked the agent to stop; the turn is still winding down.
    Cancelling,
}

impl AgentRunState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Cancelling => "cancelling",
        }
    }
}

/// What the strip needs, borrowed from the app so rendering stays stateless.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentStatus<'a> {
    pub agent: &'a str,
    pub task_id: i64,
    pub task_name: &'a str,
    pub state: AgentRunState,
    pub updates: usize,
    pub last_text: Option<&'a str>,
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

/// The live session a panel shows, borrowed from the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveSession<'a> {
    pub agent: &'a str,
    pub state: AgentRunState,
    pub updates: usize,
    /// Whether the transport closed before the turn was reported as finished.
    pub closed: bool,
    pub plan: &'a [PlanStep],
    pub tools: &'a [ToolCallView],
    pub output: &'a str,
}

/// Everything the session panel renders. The history is the persisted
/// `agent_runs` of the task, newest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentPanelView<'a> {
    pub task_id: i64,
    pub task_name: &'a str,
    pub active: Option<ActiveSession<'a>>,
    pub history: &'a [crate::domain::agent_run::AgentRun],
    /// Lines scrolled up from the newest output; `0` follows the tail.
    pub scroll: usize,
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
        AgentRunState::Starting | AgentRunState::Running => (ui.spinner_glyph(), ui.accent_style()),
    };
    let hint = match status.state {
        AgentRunState::Starting => "please wait".to_string(),
        AgentRunState::Running => "Ctrl+x cancel".to_string(),
        AgentRunState::Cancelling => "stopping…".to_string(),
    };
    let first = Line::from(vec![
        Span::styled(format!("{glyph} "), style),
        Span::styled(
            format!(
                "{} · #{} {} · {} · {} update{}",
                status.agent,
                status.task_id,
                status.task_name,
                status.state.label(),
                status.updates,
                if status.updates == 1 { "" } else { "s" }
            ),
            ui.text_style().add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("  {hint}"), ui.muted_style()),
    ]);
    let second = Line::from(Span::styled(
        status
            .last_text
            .filter(|text| !text.is_empty())
            .unwrap_or("Waiting for the agent…"),
        ui.muted_style(),
    ));
    frame.render_widget(Paragraph::new(vec![first, second]), area);
}

/// Renders the full session panel: state, plan, tool calls, streamed output and
/// the persisted history of the task. It is a modal overlay, but the global
/// `Ctrl+x` cancel still works while it is open.
pub fn render_panel(frame: &mut Frame, area: Rect, panel: &AgentPanelView<'_>, ui: &UiContext) {
    let width = area.width.saturating_sub(4).clamp(40, 100).min(area.width);
    let height = area.height.saturating_sub(2).clamp(10, 30).min(area.height);
    let popup = centered_rect(width, height, area);
    let inner = render_popup_scaffold(
        frame,
        popup,
        &format!("Agent · task #{}", panel.task_id),
        ui,
    );
    if inner.height == 0 {
        return;
    }

    let plan_rows = panel
        .active
        .map_or(0, |active| active.plan.len().min(3) as u16);
    let tool_rows = panel
        .active
        .map_or(0, |active| active.tools.len().min(3) as u16);
    let history_rows = panel.history.len().min(2) as u16;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(1 + plan_rows.max(1)),
            Constraint::Length(1 + tool_rows.max(1)),
            Constraint::Min(3),
            Constraint::Length(1 + history_rows.max(1)),
            Constraint::Length(1),
        ])
        .split(inner);
    let (header_area, plan_area, tools_area, output_area, history_area, footer_area) = (
        chunks[0], chunks[1], chunks[2], chunks[3], chunks[4], chunks[5],
    );

    render_panel_header(frame, header_area, panel, ui);
    render_plan(frame, plan_area, panel, ui);
    render_tools(frame, tools_area, panel, ui);
    render_output(frame, output_area, panel, ui);
    render_history(frame, history_area, panel, ui);

    let mut hints = vec!["Esc close", "↑↓ scroll"];
    if let Some(active) = panel.active
        && active.state != AgentRunState::Cancelling
    {
        hints.push("Ctrl+x cancel");
    }
    if panel.scroll > 0 {
        hints.push("End follow");
    }
    frame.render_widget(
        Paragraph::new(hints.join("  "))
            .style(ui.muted_style())
            .alignment(Alignment::Center),
        footer_area,
    );
}

fn render_panel_header(frame: &mut Frame, area: Rect, panel: &AgentPanelView<'_>, ui: &UiContext) {
    let lines = match panel.active {
        Some(active) => {
            let (glyph, style) = match active.state {
                AgentRunState::Cancelling => (ui.glyphs().warning, ui.warning_style()),
                AgentRunState::Starting | AgentRunState::Running => {
                    (ui.spinner_glyph(), ui.accent_style())
                }
            };
            let closed = if active.closed {
                " · connection closed"
            } else {
                ""
            };
            vec![
                Line::from(vec![
                    Span::styled(format!("{glyph} "), style),
                    Span::styled(
                        format!(
                            "{} · {} · {} update{}{closed}",
                            active.agent,
                            active.state.label(),
                            active.updates,
                            if active.updates == 1 { "" } else { "s" }
                        ),
                        ui.text_style().add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::styled(panel.task_name.to_string(), ui.muted_style()),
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
    };
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_plan(frame: &mut Frame, area: Rect, panel: &AgentPanelView<'_>, ui: &UiContext) {
    let mut lines = vec![Line::styled(
        "Plan",
        ui.muted_style().add_modifier(Modifier::BOLD),
    )];
    match panel.active {
        Some(active) if !active.plan.is_empty() => {
            for step in active.plan.iter().take(3) {
                let (glyph, style) = plan_style(&step.status, ui);
                lines.push(Line::from(vec![
                    Span::styled(format!(" {glyph} "), style),
                    Span::raw(step.content.clone()),
                ]));
            }
        }
        _ => lines.push(Line::styled(" No plan reported yet.", ui.muted_style())),
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn plan_style(status: &str, ui: &UiContext) -> (&'static str, Style) {
    match status {
        "completed" => (ui.glyphs().status_done, ui.success_style()),
        "in_progress" => (ui.glyphs().status_in_progress, ui.accent_style()),
        _ => (ui.glyphs().status_todo, ui.muted_style()),
    }
}

fn render_tools(frame: &mut Frame, area: Rect, panel: &AgentPanelView<'_>, ui: &UiContext) {
    let mut lines = vec![Line::styled(
        "Tool calls",
        ui.muted_style().add_modifier(Modifier::BOLD),
    )];
    match panel.active {
        Some(active) if !active.tools.is_empty() => {
            for tool in active.tools.iter().rev().take(3) {
                let (glyph, style) = tool_style(&tool.status, ui);
                let title = if tool.title.is_empty() {
                    "tool call"
                } else {
                    &tool.title
                };
                let kind = if tool.kind.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", tool.kind)
                };
                lines.push(Line::from(vec![
                    Span::styled(format!(" {glyph} "), style),
                    Span::raw(format!("{title}{kind}")),
                ]));
            }
        }
        _ => lines.push(Line::styled(" No tool calls yet.", ui.muted_style())),
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn tool_style(status: &str, ui: &UiContext) -> (&'static str, Style) {
    match status {
        "completed" => (ui.glyphs().success, ui.success_style()),
        "failed" => (ui.glyphs().error, ui.danger_style()),
        "in_progress" => (ui.spinner_glyph(), ui.accent_style()),
        _ => (ui.glyphs().status_todo, ui.muted_style()),
    }
}

fn render_output(frame: &mut Frame, area: Rect, panel: &AgentPanelView<'_>, ui: &UiContext) {
    let output_area = Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    };
    frame.render_widget(
        Paragraph::new("Output").style(ui.muted_style().add_modifier(Modifier::BOLD)),
        Rect { height: 1, ..area },
    );
    let output = panel
        .active
        .map_or("", |active| active.output)
        .trim_end_matches('\n');
    if output.is_empty() {
        frame.render_widget(
            Paragraph::new("Waiting for the agent's output…").style(ui.muted_style()),
            output_area,
        );
        return;
    }
    let lines: Vec<&str> = output.lines().collect();
    let height = output_area.height as usize;
    let max_scroll = lines.len().saturating_sub(height);
    let scroll = panel.scroll.min(max_scroll);
    let end = lines.len().saturating_sub(scroll);
    let start = end.saturating_sub(height);
    let visible: Vec<Line> = lines[start..end]
        .iter()
        .map(|line| Line::from(*line))
        .collect();
    frame.render_widget(Paragraph::new(visible), output_area);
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

fn render_history(frame: &mut Frame, area: Rect, panel: &AgentPanelView<'_>, ui: &UiContext) {
    let mut lines = vec![Line::styled(
        "History",
        ui.muted_style().add_modifier(Modifier::BOLD),
    )];
    if panel.history.is_empty() {
        lines.push(Line::styled(" No previous runs.", ui.muted_style()));
    } else {
        for run in panel.history.iter().take(2) {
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
            let summary = run.summary.as_deref().unwrap_or("no summary");
            let ellipsis = if ui.glyphs().is_ascii() { "..." } else { "…" };
            let summary = shorten(summary, 36, ellipsis);
            lines.push(Line::from(vec![
                Span::styled(format!(" {glyph} "), style),
                Span::raw(format!(
                    "{} · {} · {}",
                    run.agent_profile,
                    run.status.label(),
                    run.started_at
                )),
                Span::styled(format!("  {summary}"), ui.muted_style()),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// Renders the profile picker shown when more than one agent is configured.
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

    fn status(state: AgentRunState) -> AgentStatus<'static> {
        AgentStatus {
            agent: "claude",
            task_id: 205,
            task_name: "Send a task to an agent",
            state,
            updates: 3,
            last_text: Some("Reading the repository"),
        }
    }

    #[test]
    fn running_strip_shows_the_profile_task_progress_and_cancel_hint() {
        let text = render_status_text(&status(AgentRunState::Running));
        assert!(text.contains("claude"), "{text}");
        assert!(text.contains("#205 Send a task to an agent"), "{text}");
        assert!(text.contains("running"), "{text}");
        assert!(text.contains("3 updates"), "{text}");
        assert!(text.contains("Ctrl+x cancel"), "{text}");
        assert!(text.contains("Reading the repository"), "{text}");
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

    #[test]
    fn strip_uses_the_muted_placeholder_without_agent_text() {
        let mut status = status(AgentRunState::Running);
        status.last_text = None;
        let text = render_status_text(&status);
        assert!(text.contains("Waiting for the agent"), "{text}");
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
        }
    }

    #[test]
    fn panel_snapshot_with_a_live_session() {
        let plan = vec![
            PlanStep {
                content: "Read the task and the repository".to_string(),
                status: "completed".to_string(),
            },
            PlanStep {
                content: "Implement the panel".to_string(),
                status: "in_progress".to_string(),
            },
            PlanStep {
                content: "Run the tests".to_string(),
                status: "pending".to_string(),
            },
        ];
        let tools = vec![
            ToolCallView {
                id: "call-1".to_string(),
                title: "Read src/app/agents.rs".to_string(),
                kind: "read".to_string(),
                status: "completed".to_string(),
            },
            ToolCallView {
                id: "call-2".to_string(),
                title: "Run cargo test".to_string(),
                kind: "execute".to_string(),
                status: "in_progress".to_string(),
            },
        ];
        let output = "Reading the current agent state.\n\
                      Adding the plan and tool sections.\n\
                      Running the rendering tests.\n\
                      All green.";
        let history = vec![history_run(
            "claude",
            crate::domain::agent_run::AgentRunStatus::Finished,
            "Agent run finished with claude (end_turn).",
        )];
        let active = ActiveSession {
            agent: "claude",
            state: AgentRunState::Running,
            updates: 12,
            closed: false,
            plan: &plan,
            tools: &tools,
            output,
        };
        let panel = AgentPanelView {
            task_id: 208,
            task_name: "Persistir historial de ejecuciones",
            active: Some(active),
            history: &history,
            scroll: 0,
        };

        insta::assert_snapshot!(render_panel_text(&panel, 90, 28, &UiContext::default()));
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
            scroll: 0,
        };

        insta::assert_snapshot!(render_panel_text(&panel, 90, 24, &UiContext::default()));
    }

    #[test]
    fn panel_uses_the_ascii_glyphs_and_marks_scrolled_output() {
        let plan = vec![PlanStep {
            content: "Done step".to_string(),
            status: "completed".to_string(),
        }];
        let tools = vec![ToolCallView {
            id: "call-1".to_string(),
            title: "Read".to_string(),
            kind: "read".to_string(),
            status: "completed".to_string(),
        }];
        let output = (1..=30)
            .map(|line| format!("line{line:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let history = vec![history_run(
            "claude",
            crate::domain::agent_run::AgentRunStatus::Finished,
            "done",
        )];
        let active = ActiveSession {
            agent: "claude",
            state: AgentRunState::Running,
            updates: 1,
            closed: false,
            plan: &plan,
            tools: &tools,
            output: &output,
        };
        let panel = AgentPanelView {
            task_id: 208,
            task_name: "Task",
            active: Some(active),
            history: &history,
            scroll: 3,
        };
        let ui = UiContext::default()
            .with_glyphs(crate::screens::components::glyphs::Glyphs::ascii())
            .with_reduced_motion(true);
        let text = render_panel_text(&panel, 90, 24, &ui);

        assert!(text.contains("Esc close"), "{text}");
        assert!(text.contains("End follow"), "{text}");
        assert!(text.contains("* claude"), "spinner is ASCII: {text}");
        assert!(!text.contains('✔'), "{text}");
        assert!(!text.contains('…'), "{text}");
        // Scrolled three lines up from the tail: the newest lines disappear.
        assert!(!text.contains("line01"), "{text}");
        assert!(text.contains("line20"), "{text}");
        assert!(!text.contains("line30"), "{text}");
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
}
