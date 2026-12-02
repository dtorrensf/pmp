// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Modal conversation for the form assistant (C20).
//!
//! It shows the draft conversation, the agent's streamed answer, the validated
//! proposal with the fields it would overwrite and a one-line message box. The
//! form stays behind the modal and is never rebuilt, so cancelling preserves
//! every manual edit.

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::Line,
    widgets::{Block, Borders, Paragraph, Wrap},
};

use crate::screens::UiContext;
use crate::screens::components::popup::{centered_rect, render_popup_scaffold};
use crate::screens::components::scroll::wrapped_line_count;

/// Lifecycle shown in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssistantState {
    Starting,
    ChoosingModel,
    Running,
    Waiting,
    Closed,
}

impl AssistantState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::ChoosingModel => "choosing model",
            Self::Running => "replying",
            Self::Waiting => "waiting for you",
            Self::Closed => "connection closed",
        }
    }
}

/// Who wrote one conversation line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageRole {
    User,
    Agent,
    Notice,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageView<'a> {
    pub role: MessageRole,
    pub text: &'a str,
}

/// One field the proposal would overwrite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangeView<'a> {
    pub field: &'a str,
    pub before: &'a str,
    pub after: &'a str,
}

/// A validated proposal, ready to display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProposalView<'a> {
    pub summary: Option<&'a str>,
    pub changes: Vec<ChangeView<'a>>,
}

/// Everything the modal needs to draw one frame.
#[derive(Debug, Clone)]
pub struct AssistantView<'a> {
    pub title: &'a str,
    pub agent: &'a str,
    pub model: Option<&'a str>,
    pub state: AssistantState,
    pub turn: u32,
    pub messages: Vec<MessageView<'a>>,
    pub streaming: &'a str,
    pub proposal: Option<ProposalView<'a>>,
    pub error: Option<&'a str>,
    pub input: &'a str,
    pub cursor: usize,
    /// Lines scrolled up from the newest message.
    pub scroll: usize,
}

pub fn render(frame: &mut Frame, area: Rect, view: &AssistantView<'_>, ui: &UiContext) {
    if area.width < 20 || area.height < 10 {
        return;
    }
    let width = area.width.saturating_sub(4).clamp(40, 110).min(area.width);
    let height = area.height.saturating_sub(2).max(10).min(area.height);
    let popup = centered_rect(width, height, area);
    let inner = render_popup_scaffold(frame, popup, &format!("Assist · {}", view.title), ui);
    if inner.height < 6 {
        return;
    }

    let proposal_height = view.proposal.as_ref().map_or(0, |proposal| {
        (proposal.changes.len() as u16 + 3).clamp(3, 10)
    });
    let error_height = if view.error.is_some() { 2 } else { 0 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(4),
            Constraint::Length(proposal_height),
            Constraint::Length(error_height),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(inner);
    let (header, conversation, proposal_area, error_area, input, footer) = (
        chunks[0], chunks[1], chunks[2], chunks[3], chunks[4], chunks[5],
    );

    render_header(frame, header, view, ui);
    render_conversation(frame, conversation, view, ui);
    if let Some(proposal) = &view.proposal {
        render_proposal(frame, proposal_area, proposal, ui);
    }
    if let Some(error) = view.error {
        frame.render_widget(
            Paragraph::new(error.to_string())
                .style(ui.warning_style())
                .wrap(Wrap { trim: true }),
            error_area,
        );
    }
    render_input(frame, input, view, ui);
    frame.render_widget(
        Paragraph::new("Enter send · Ctrl+y apply · Esc close · PgUp/PgDn scroll")
            .style(ui.muted_style())
            .alignment(Alignment::Center),
        footer,
    );
}

fn render_header(frame: &mut Frame, area: Rect, view: &AssistantView<'_>, ui: &UiContext) {
    let (glyph, style) = match view.state {
        AssistantState::Running => (ui.spinner_glyph(), ui.accent_style()),
        AssistantState::Waiting => (ui.glyphs().status_done, ui.success_style()),
        AssistantState::Closed => (ui.glyphs().warning, ui.warning_style()),
        AssistantState::Starting | AssistantState::ChoosingModel => {
            (ui.spinner_glyph(), ui.accent_style())
        }
    };
    let model = view
        .model
        .filter(|model| !model.is_empty())
        .map(|model| format!(" · {model}"))
        .unwrap_or_default();
    let turn = if view.turn > 0 {
        format!(" · turn {}", view.turn)
    } else {
        String::new()
    };
    let lines = vec![
        Line::from(vec![
            ratatui::text::Span::styled(format!("{glyph} "), style),
            ratatui::text::Span::styled(
                format!("{} · {}{model}{turn}", view.agent, view.state.label()),
                ui.text_style().add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::styled(
            "The agent proposes fields; nothing is created until you apply and save.",
            ui.muted_style(),
        ),
    ];
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_conversation(frame: &mut Frame, area: Rect, view: &AssistantView<'_>, ui: &UiContext) {
    let block = Block::default()
        .title(" Conversation ")
        .borders(Borders::ALL)
        .border_style(ui.border_style());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<(MessageRole, String)> = view
        .messages
        .iter()
        .map(|message| (message.role, message.text.to_string()))
        .collect();
    if !view.streaming.trim().is_empty() {
        lines.push((MessageRole::Agent, view.streaming.to_string()));
    }
    if lines.is_empty() {
        frame.render_widget(
            Paragraph::new("Describe the record you want to create, or ask a question.")
                .style(ui.muted_style())
                .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }

    let mut spans: Vec<Line> = Vec::new();
    for (index, (role, text)) in lines.iter().enumerate() {
        if index > 0 {
            spans.push(Line::default());
        }
        let (label, style) = match role {
            MessageRole::User => ("You", ui.accent_style()),
            MessageRole::Agent => ("Agent", ui.text_style().add_modifier(Modifier::BOLD)),
            MessageRole::Notice => ("PMP", ui.muted_style()),
        };
        spans.push(Line::styled(format!("{label}:"), style));
        for line in text.lines() {
            spans.push(Line::styled(format!("  {line}"), ui.text_style()));
        }
    }
    let text = ratatui::text::Text::from(spans);
    let total = wrapped_line_count(&text.to_string(), inner.width);
    let max_scroll = total.saturating_sub(inner.height as usize);
    let offset = max_scroll.saturating_sub(view.scroll.min(max_scroll));
    frame.render_widget(
        Paragraph::new(text)
            .wrap(Wrap { trim: false })
            .scroll((offset as u16, 0)),
        inner,
    );
}

fn render_proposal(frame: &mut Frame, area: Rect, proposal: &ProposalView<'_>, ui: &UiContext) {
    let block = Block::default()
        .title(" Proposal · Ctrl+y applies ")
        .borders(Borders::ALL)
        .border_style(ui.border_style());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let mut lines = Vec::new();
    if let Some(summary) = proposal
        .summary
        .filter(|summary| !summary.trim().is_empty())
    {
        lines.push(Line::styled(summary.to_string(), ui.muted_style()));
    }
    for change in &proposal.changes {
        lines.push(Line::from(vec![
            ratatui::text::Span::styled(
                format!("{}: ", change.field),
                ui.muted_style().add_modifier(Modifier::BOLD),
            ),
            ratatui::text::Span::styled(one_line(change.before), ui.text_style()),
            ratatui::text::Span::styled(" → ", ui.accent_style()),
            ratatui::text::Span::styled(one_line(change.after), ui.text_style()),
        ]));
    }
    if lines.is_empty() {
        lines.push(Line::styled("No field changes.", ui.muted_style()));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

fn one_line(text: &str) -> String {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    if lines.next().is_some() {
        format!("{first}…")
    } else {
        first.to_string()
    }
}

fn render_input(frame: &mut Frame, area: Rect, view: &AssistantView<'_>, ui: &UiContext) {
    let block = Block::default()
        .title(" Your message ")
        .borders(Borders::TOP)
        .border_style(ui.border_focus_style());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            ratatui::text::Span::styled("> ", ui.accent_style()),
            ratatui::text::Span::styled(view.input, ui.text_style()),
        ]))
        .block(block)
        .wrap(Wrap { trim: false }),
        area,
    );
    let before = format!("> {}", chars_before(view.input, view.cursor));
    let x = area
        .x
        .saturating_add(unicode_width::UnicodeWidthStr::width(before.as_str()) as u16);
    let y = area.y.saturating_add(1);
    if x < area.right() {
        frame.set_cursor_position((x, y));
    }
}

fn chars_before(text: &str, cursor: usize) -> &str {
    let end = text
        .char_indices()
        .nth(cursor)
        .map_or(text.len(), |(index, _)| index);
    &text[..end]
}

/// Style helper kept local so the modal does not need to grow [`UiContext`].
#[allow(dead_code)]
fn dim(style: Style, ui: &UiContext) -> Style {
    style.patch(ui.muted_style())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn view() -> AssistantView<'static> {
        AssistantView {
            title: "New task",
            agent: "claude",
            model: Some("opus"),
            state: AssistantState::Waiting,
            turn: 1,
            messages: vec![
                MessageView {
                    role: MessageRole::User,
                    text: "Write the requirements",
                },
                MessageView {
                    role: MessageRole::Agent,
                    text: "Done; review the proposal.",
                },
            ],
            streaming: "",
            proposal: Some(ProposalView {
                summary: Some("Clearer scope"),
                changes: vec![ChangeView {
                    field: "requirements",
                    before: "old",
                    after: "- one\\n- two",
                }],
            }),
            error: None,
            input: "add tests",
            cursor: 2,
            scroll: 0,
        }
    }

    #[test]
    fn the_modal_shows_the_conversation_proposal_and_input() {
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), &view(), &UiContext::default()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("Assist · New task"), "{text}");
        assert!(text.contains("claude"), "{text}");
        assert!(text.contains("Write the requirements"), "{text}");
        assert!(text.contains("Clearer scope"), "{text}");
        assert!(text.contains("requirements"), "{text}");
        assert!(text.contains("add tests"), "{text}");
        assert!(text.contains("Ctrl+y apply"), "{text}");
    }

    #[test]
    fn the_modal_renders_before_any_message_arrives() {
        let mut view = view();
        view.messages.clear();
        view.proposal = None;
        view.state = AssistantState::Starting;
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render(frame, frame.area(), &view, &UiContext::default()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("Describe the record"), "{text}");
        assert!(text.contains("starting"), "{text}");
    }
}
