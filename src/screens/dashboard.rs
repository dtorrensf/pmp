// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Gauge, List, ListItem, Paragraph, Sparkline, Wrap},
};
use unicode_width::UnicodeWidthStr;

use crate::application;
use crate::application::stats::{
    ACTIVITY_DAYS, completion_percentage, completions_per_day, percent, today_epoch_day,
};
use crate::db::repository::Repository;
use crate::domain::project::Project;
use crate::domain::task::{Status, Task, TaskCounts};
use crate::domain::version::Version;
use crate::screens::UiContext;
use crate::screens::components::confirm_dialog::{ConfirmDialog, ConfirmState};
use crate::screens::components::empty_state::EmptyState;
use crate::screens::components::help::{self, HelpSection};
use crate::screens::components::keys::key;
use crate::screens::components::list_navigation::move_selection;
use crate::screens::components::motion::Tween;
use crate::screens::components::scroll::{
    ListScroll, TextScroll, list_rows, render_list_scrollbar, wrapped_line_count,
};
use crate::screens::components::stacked_bar::{
    STATUS_ROW_OVERHEAD, stacked_bar_spans, status_rows,
};
use crate::screens::{AUTO_REFRESH_INTERVAL, Action, Component, Screen};

/// Width, in cells, of the stacked progress bar of each version.
const VERSION_BAR_WIDTH: usize = 10;

/// Narrowest progress row that still fits the activity sparkline.
const MIN_WIDTH_FOR_ACTIVITY: u16 = 50;

/// One row of the versions list: the version plus its task progress.
#[derive(Debug, Clone, PartialEq)]
pub struct VersionRow {
    pub version: Version,
    pub todo: u64,
    pub in_progress: u64,
    pub in_review: u64,
    pub done: u64,
    pub total: u64,
    pub percentage: u64,
}

impl VersionRow {
    /// Name column, e.g. `v0.1.0 [Open]`.
    fn name_column(&self) -> String {
        format!("{} [{}]", self.version.name, self.version.status.label())
    }

    /// One list line: name, stacked bar, percentage and counts per status, e.g.
    /// `v0.1.0 [Open]  ██████████ (100%)  todo(0) in-progress(0) in-review(0) done(1)`.
    /// `name_width` pads the name column so the bars line up across rows.
    pub fn line(&self, name_width: usize, ui: &UiContext) -> Line<'static> {
        let parts = [
            ("todo", self.todo, Status::Todo),
            ("in-progress", self.in_progress, Status::InProgress),
            ("in-review", self.in_review, Status::InReview),
            ("done", self.done, Status::Done),
        ];
        let mut spans = vec![
            Span::styled(
                pad_display(&self.name_column(), name_width),
                ui.version_status_style(self.version.status),
            ),
            Span::raw("  "),
        ];
        spans.extend(stacked_bar_spans(
            [self.todo, self.in_progress, self.in_review, self.done],
            VERSION_BAR_WIDTH,
            ui,
        ));
        spans.push(Span::raw(format!(" ({}%)  ", self.percentage)));
        for (i, (label, count, status)) in parts.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(
                format!("{label}({count})"),
                ui.status_style(*status),
            ));
        }
        Line::from(spans)
    }
}

pub struct ProjectDashboard {
    repo: Arc<dyn Repository>,
    project_id: i64,
    project: Option<Project>,
    /// Every task of the project; charts and the gauge aggregate over these.
    all_tasks: Vec<Task>,
    versions: Vec<VersionRow>,
    selected: usize,
    confirm_delete: ConfirmState,
    description_scroll: TextScroll,
    versions_scroll: ListScroll,
    /// Eased fill of the progress gauge.
    gauge: Tween,
}

impl ProjectDashboard {
    pub const KEYBINDINGS: &[(KeyEvent, &'static str)] = &[
        (key(KeyCode::Char('j')), "Down"),
        (key(KeyCode::Char('k')), "Up"),
        (key(KeyCode::Up), "Up"),
        (key(KeyCode::Down), "Down"),
        (key(KeyCode::Enter), "Open"),
        (key(KeyCode::Char('c')), "New Version"),
        (key(KeyCode::Char('v')), "Edit Version"),
        (key(KeyCode::Char('d')), "Delete"),
        (key(KeyCode::Char('r')), "Cycle Status"),
        (key(KeyCode::Char('e')), "Edit Project"),
        (key(KeyCode::PageDown), "Scroll description"),
        (key(KeyCode::PageUp), "Scroll description"),
        (key(KeyCode::Esc), "Back"),
        (key(KeyCode::Char('q')), "Quit"),
    ];

    pub fn new(repo: Arc<dyn Repository>) -> Self {
        Self {
            repo,
            project_id: 0,
            project: None,
            all_tasks: Vec::new(),
            versions: Vec::new(),
            selected: 0,
            confirm_delete: ConfirmState::default(),
            description_scroll: TextScroll::new(),
            versions_scroll: ListScroll::new(),
            gauge: Tween::settled(0.0),
        }
    }

    /// Fraction of the project's tasks that are done, for the gauge.
    fn gauge_ratio(&self) -> f64 {
        let counts = TaskCounts::of(&self.all_tasks);
        let total = counts.total();
        if total == 0 {
            0.0
        } else {
            counts.done as f64 / total as f64
        }
    }

    pub fn set_project_id(&mut self, project_id: i64) {
        self.project_id = project_id;
    }

    /// Versions of the project with their progress, open ones first.
    pub fn versions(&self) -> &[VersionRow] {
        &self.versions
    }

    pub fn selected_version(&self) -> usize {
        self.selected
    }

    pub fn set_selected_version(&mut self, index: usize) {
        self.selected = index.min(self.versions.len().saturating_sub(1));
    }

    /// Every task of the project, across versions.
    pub fn all_tasks(&self) -> &[Task] {
        &self.all_tasks
    }

    pub fn is_confirming_delete(&self) -> bool {
        self.confirm_delete.is_open()
    }

    fn load(&mut self) -> anyhow::Result<()> {
        self.project = Some(application::projects::get(
            self.repo.as_ref(),
            self.project_id,
        )?);
        self.all_tasks = application::tasks::list_by_project(self.repo.as_ref(), self.project_id)?;
        let versions = application::versions::list(self.repo.as_ref(), self.project_id)?;
        self.versions = versions
            .into_iter()
            .map(|version| {
                let version_id = version.id.unwrap_or(-1);
                let counts = TaskCounts::from_tasks(
                    self.all_tasks.iter().filter(|t| t.version_id == version_id),
                );
                let total = u64::from(counts.total());
                let done = u64::from(counts.done);
                let percentage = percent(done, total);
                VersionRow {
                    version,
                    todo: counts.todo.into(),
                    in_progress: counts.in_progress.into(),
                    in_review: counts.in_review.into(),
                    done,
                    total,
                    percentage,
                }
            })
            .collect();
        self.selected = self.selected.min(self.versions.len().saturating_sub(1));
        self.description_scroll.reset();
        Ok(())
    }

    fn selected_row(&self) -> Option<&VersionRow> {
        self.versions.get(self.selected)
    }
}

impl Component for ProjectDashboard {
    fn init(&mut self) -> anyhow::Result<()> {
        self.confirm_delete.close();
        self.load()?;
        // Opening the project shows its real progress at once; only later
        // changes are animated.
        self.gauge = Tween::settled(self.gauge_ratio());
        Ok(())
    }

    fn refresh(&mut self) -> anyhow::Result<()> {
        self.load()
    }

    fn tick(&mut self, ui: &UiContext) {
        self.gauge.set(self.gauge_ratio(), ui.motion());
    }

    fn help_sections(&self) -> Vec<HelpSection> {
        help::sections(self.keybindings(), |label| match label {
            "Down" | "Up" | "Open" | "Scroll description" => help::NAVIGATION,
            "Edit Project" => help::PROJECTS,
            "New Version" | "Edit Version" | "Delete" | "Cycle Status" => help::VERSIONS,
            _ => help::APPLICATION,
        })
    }

    fn keybindings(&self) -> &'static [(KeyEvent, &'static str)] {
        Self::KEYBINDINGS
    }

    fn auto_refresh_interval(&self) -> Option<Duration> {
        (!self.confirm_delete.is_open()).then_some(AUTO_REFRESH_INTERVAL)
    }

    fn handle_event(&mut self, event: &Event) -> Option<Action> {
        let Event::Key(KeyEvent {
            code,
            kind: KeyEventKind::Press,
            ..
        }) = event
        else {
            return None;
        };
        let code = *code;

        if self.confirm_delete.is_open() {
            return self.confirm_delete.answer(code);
        }

        match code {
            KeyCode::PageUp => {
                self.description_scroll.page_up();
                return None;
            }
            KeyCode::PageDown => {
                self.description_scroll.page_down();
                return None;
            }
            _ => {}
        }

        let project_id = self.project_id;
        match code {
            KeyCode::Char('q') => Some(Action::Quit),
            KeyCode::Char('j' | 'k') | KeyCode::Up | KeyCode::Down => {
                move_selection(&mut self.selected, self.versions.len(), code);
                None
            }
            KeyCode::Enter => self.selected_row().and_then(|row| {
                row.version.id.map(|version_id| {
                    Action::Navigate(Screen::VersionDashboard {
                        project_id,
                        version_id,
                    })
                })
            }),
            KeyCode::Char('c') => Some(Action::Navigate(Screen::VersionForm {
                project_id,
                version_id: None,
            })),
            KeyCode::Char('v') => {
                let row = self.selected_row()?;
                let version_id = row.version.id?;
                Some(Action::Navigate(Screen::VersionForm {
                    project_id,
                    version_id: Some(version_id),
                }))
            }
            KeyCode::Char('e') => Some(Action::Navigate(Screen::ProjectForm {
                project_id: Some(project_id),
            })),
            KeyCode::Char('d') => {
                let row = self.selected_row()?;
                let version_id = row.version.id?;
                let message = format!(
                    "Delete version {}? Its tasks will be removed.",
                    row.version.name
                );
                self.confirm_delete.open(
                    ConfirmDialog::new(message, Action::DeleteVersion { version_id })
                        .with_title("Delete version"),
                );
                None
            }
            KeyCode::Char('r') => {
                let row = self.selected_row()?;
                Some(Action::SaveVersion {
                    version_id: row.version.id,
                    project_id,
                    name: row.version.name.clone(),
                    description: row.version.description.clone(),
                    status: row.version.status.next(),
                })
            }
            KeyCode::Backspace | KeyCode::Esc => Some(Action::Navigate(Screen::ProjectList)),
            _ => None,
        }
    }

    fn render(&self, frame: &mut Frame, area: Rect, ui: &UiContext) {
        let project_name = self
            .project
            .as_ref()
            .map(|p| p.name.as_str())
            .unwrap_or("Project")
            .to_uppercase();
        let project_description = self
            .project
            .as_ref()
            .map(|p| p.description.as_str())
            .unwrap_or("");
        let working_dir = self.project.as_ref().and_then(|p| p.working_dir.as_deref());

        let outer_block = Block::default()
            .title(project_name.to_string())
            .borders(Borders::ALL);
        let inner = outer_block.inner(area);
        frame.render_widget(outer_block, area);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(6),
                Constraint::Length(3),
                Constraint::Min(0),
            ])
            .split(inner);

        let desc_block = Block::default().borders(Borders::BOTTOM);
        let desc_inner = desc_block.inner(chunks[0]);
        let (desc_text, desc_lines) = match working_dir {
            Some(dir) => (
                Text::from(vec![
                    Line::styled(dir.to_string(), ui.muted_style()),
                    Line::raw(project_description.to_string()),
                ]),
                wrapped_line_count(dir, desc_inner.width)
                    + wrapped_line_count(project_description, desc_inner.width),
            ),
            None => (
                Text::from(project_description.to_string()),
                wrapped_line_count(project_description, desc_inner.width),
            ),
        };
        let desc_offset = self.description_scroll.sync(desc_lines, desc_inner.height);
        let desc = Paragraph::new(desc_text)
            .block(desc_block)
            .wrap(Wrap { trim: true })
            .scroll((desc_offset, 0));
        frame.render_widget(desc, chunks[0]);

        let counts = TaskCounts::of(&self.all_tasks);
        let status_block = Block::default().title("Status").borders(Borders::ALL);
        let status_inner = status_block.inner(chunks[1]);
        frame.render_widget(status_block, chunks[1]);
        // One row per status; the bar takes the width left by the label and
        // the count, so narrow terminals shorten the bar, never the text.
        let bar_width = (status_inner.width as usize).saturating_sub(STATUS_ROW_OVERHEAD);
        frame.render_widget(
            Paragraph::new(Text::from(status_rows(counts, bar_width, ui))),
            status_inner,
        );

        let total = u64::from(counts.total());
        let done = u64::from(counts.done);
        let percentage = completion_percentage(&self.all_tasks);
        let gauge = Gauge::default()
            .block(Block::default().title("Progress").borders(Borders::ALL))
            .ratio(self.gauge.value(ui.motion()))
            .use_unicode(true)
            .label(format!("{done}/{total} tasks ({percentage}%)"));
        // The activity sparkline sits beside the gauge when there is room.
        if chunks[2].width >= MIN_WIDTH_FOR_ACTIVITY {
            let [gauge_area, activity_area] = Layout::horizontal([
                Constraint::Min(0),
                Constraint::Length(ACTIVITY_DAYS as u16 + 2),
            ])
            .areas(chunks[2]);
            frame.render_widget(gauge, gauge_area);
            let counts = completions_per_day(&self.all_tasks, today_epoch_day());
            let activity = Sparkline::default()
                .block(Block::default().title("14 days").borders(Borders::ALL))
                .data(counts)
                .style(ui.status_style(Status::Done));
            frame.render_widget(activity, activity_area);
        } else {
            frame.render_widget(gauge, chunks[2]);
        }

        self.render_versions(frame, chunks[3], ui);
    }
}

impl ProjectDashboard {
    fn render_versions(&self, frame: &mut Frame, area: Rect, ui: &UiContext) {
        self.render_versions_list(frame, area, ui);
        // The list stays visible, dimmed, behind the confirmation modal, which
        // is centered on the whole screen rather than on the versions list.
        if let Some(dialog) = self.confirm_delete.dialog() {
            dialog.render(frame, frame.area(), ui);
        }
    }

    fn render_versions_list(&self, frame: &mut Frame, area: Rect, ui: &UiContext) {
        let block = Block::default().title("Versions").borders(Borders::ALL);
        if self.versions.is_empty() {
            let inner = block.inner(area);
            frame.render_widget(block, area);
            EmptyState::new("No versions yet")
                .with_icon(ui.status_icon(Status::Todo))
                .with_hint("Press c to create one.")
                .render(frame, inner, ui);
            return;
        }
        // Rows that fit inside the top and bottom borders.
        let row_height = list_rows(area, 0);
        let range =
            self.versions_scroll
                .visible_range(self.versions.len(), self.selected, row_height);
        let lines = version_lines(&self.versions, ui);
        let items: Vec<ListItem> = lines[range.clone()]
            .iter()
            .enumerate()
            .map(|(offset, line)| {
                let i = range.start + offset;
                // A marker in front of the selected version; the same width
                // on the others keeps the columns aligned.
                let marker = if i == self.selected {
                    format!("{} ", ui.glyphs().selection)
                } else {
                    "  ".to_string()
                };
                let mut line = line.clone();
                line.spans.insert(0, Span::raw(marker));
                ListItem::new(line)
            })
            .collect();
        frame.render_widget(List::new(items).block(block), area);

        render_list_scrollbar(frame, area, 0, self.versions.len(), range.start);
    }
}

/// Right-pads `text` with spaces to `width` terminal columns.
fn pad_display(text: &str, width: usize) -> String {
    let fill = width.saturating_sub(text.width());
    format!("{text}{}", " ".repeat(fill))
}

/// Lines for the versions list. The name column is padded to the longest
/// name so every bar starts at the same column.
fn version_lines(rows: &[VersionRow], ui: &UiContext) -> Vec<Line<'static>> {
    let name_width = rows
        .iter()
        .map(|row| row.name_column().width())
        .max()
        .unwrap_or(0);
    rows.iter().map(|row| row.line(name_width, ui)).collect()
}

#[cfg(test)]
mod tests {
    use crate::db::repository::*;
    use std::sync::Arc;

    use crossterm::event::KeyCode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::db::stub::StubRepository;
    use crate::domain::task::{Priority, Status};
    use crate::domain::version::VersionStatus;
    use crate::screens::test_utils::{buffer_to_string, key_event, render_to_string};
    use crate::screens::{Component, Screen};

    use super::*;

    /// Project "Alpha" with the default `v0` (5 tasks) and `v0.1.0` (1 done task).
    fn setup_with_tasks() -> (Arc<StubRepository>, ProjectDashboard, i64) {
        let repo = Arc::new(StubRepository::default());
        let project_id = repo
            .create_project("Alpha", "First project", None)
            .unwrap()
            .id
            .unwrap();
        let v0 = repo.default_version_id(project_id).unwrap();
        // Versions are created in Backlog; these fixtures exercise an active one.
        let v0_row = repo.get_version(v0).unwrap();
        repo.update_version(v0, &v0_row.name, &v0_row.description, VersionStatus::Open)
            .unwrap();
        for (name, status) in [
            ("T1", Status::Todo),
            ("T2", Status::Todo),
            ("T3", Status::Todo),
            ("T4", Status::InProgress),
            ("T5", Status::Done),
        ] {
            repo.create_task(project_id, v0, name, "", status, Priority::Low)
                .unwrap();
        }
        let v1 = repo
            .create_version(project_id, "v0.1.0", "")
            .unwrap()
            .id
            .unwrap();
        repo.update_version(v1, "v0.1.0", "", VersionStatus::Open)
            .unwrap();
        repo.create_task(project_id, v1, "R1", "", Status::Done, Priority::Low)
            .unwrap();
        let mut dashboard = ProjectDashboard::new(repo.clone());
        dashboard.set_project_id(project_id);
        dashboard.init().unwrap();
        (repo, dashboard, project_id)
    }

    fn ui() -> UiContext {
        UiContext::default()
    }

    fn render_text(dashboard: &ProjectDashboard) -> String {
        let backend = TestBackend::new(70, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| dashboard.render(frame, frame.area(), &ui()))
            .unwrap();
        buffer_to_string(terminal.backend().buffer())
    }

    #[test]
    fn pad_display_pads_by_terminal_columns() {
        // "中文" is 4 columns, so 4 spaces bring it to the 8-column target.
        assert_eq!(pad_display("中文", 8).width(), 8);
        assert_eq!(pad_display("v1", 5), "v1   ");
        assert_eq!(pad_display("toolong", 3), "toolong");
    }

    #[test]
    fn auto_refresh_interval_is_five_seconds() {
        let (_repo, dashboard, _id) = setup_with_tasks();
        assert_eq!(
            dashboard.auto_refresh_interval(),
            Some(Duration::from_secs(5))
        );
    }

    #[test]
    fn auto_refresh_interval_is_none_while_confirming_delete() {
        let (_repo, mut dashboard, _id) = setup_with_tasks();
        dashboard.handle_event(&key_event(KeyCode::Char('d')));
        assert_eq!(dashboard.auto_refresh_interval(), None);
    }

    /// Concatenated text of a line, without styles.
    fn plain(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn versions_are_listed_with_bar_and_counts() {
        let (_repo, dashboard, _id) = setup_with_tasks();
        let lines: Vec<String> = dashboard
            .versions()
            .iter()
            .map(|row| plain(&row.line(0, &ui())))
            .collect();
        assert_eq!(
            lines[0],
            "v0.1.0 [Open]  ██████████ (100%)  todo(0) in-progress(0) in-review(0) done(1)"
        );
        assert_eq!(
            lines[1],
            "v0 [Open]  ██████████ (20%)  todo(3) in-progress(1) in-review(0) done(1)"
        );
    }

    #[test]
    fn version_progress_counts_only_its_tasks() {
        let (_repo, dashboard, _id) = setup_with_tasks();
        let v0 = dashboard
            .versions()
            .iter()
            .find(|r| r.version.name == "v0")
            .unwrap();
        assert_eq!(
            (
                v0.todo,
                v0.in_progress,
                v0.in_review,
                v0.done,
                v0.total,
                v0.percentage
            ),
            (3, 1, 0, 1, 5, 20)
        );
    }

    #[test]
    fn dashboard_shows_the_project_working_dir() {
        let repo = Arc::new(StubRepository::default());
        let project_id = repo
            .create_project("Alpha", "First project", Some("/srv/repos/alpha"))
            .unwrap()
            .id
            .unwrap();
        let mut dashboard = ProjectDashboard::new(repo);
        dashboard.set_project_id(project_id);
        dashboard.init().unwrap();

        let text = render_text(&dashboard);
        assert!(text.contains("/srv/repos/alpha"), "{text}");
        assert!(text.contains("First project"), "{text}");
    }

    #[test]
    fn version_without_tasks_shows_empty_bar() {
        let repo = Arc::new(StubRepository::default());
        let project_id = repo.create_project("Empty", "", None).unwrap().id.unwrap();
        let mut dashboard = ProjectDashboard::new(repo.clone());
        dashboard.set_project_id(project_id);
        dashboard.init().unwrap();
        assert_eq!(
            plain(&dashboard.versions()[0].line(0, &ui())),
            "v0 [Backlog]  ░░░░░░░░░░ (0%)  todo(0) in-progress(0) in-review(0) done(0)"
        );
    }

    #[test]
    fn version_bars_line_up_across_rows() {
        let (repo, mut dashboard, project_id) = setup_with_tasks();
        repo.create_version(project_id, "v10.0.0-rc1", "").unwrap();
        dashboard.refresh().unwrap();
        let columns: Vec<usize> = version_lines(dashboard.versions(), &ui())
            .iter()
            .map(|line| {
                plain(line)
                    .chars()
                    .position(|c| c == '█' || c == '░')
                    .unwrap()
            })
            .collect();
        assert_eq!(columns.len(), 3);
        assert!(columns.iter().all(|&c| c == columns[0]), "{columns:?}");
    }

    #[test]
    fn task_counts_aggregate_over_all_versions() {
        let (_repo, dashboard, _id) = setup_with_tasks();
        assert_eq!(
            TaskCounts::of(dashboard.all_tasks()),
            TaskCounts {
                todo: 3,
                in_progress: 1,
                in_review: 0,
                done: 2,
            }
        );
    }

    #[test]
    fn gauge_shows_done_over_total_across_versions() {
        let (_repo, dashboard, _id) = setup_with_tasks();
        assert!(render_text(&dashboard).contains("2/6 tasks (33%)"));
    }

    #[test]
    fn status_rows_show_each_status_with_count_and_share() {
        let (_repo, dashboard, _id) = setup_with_tasks();
        let text = render_text(&dashboard);
        assert!(
            text.contains("Todo") && text.contains("  3  ( 50%)"),
            "{text}"
        );
        assert!(
            text.contains("In Progress") && text.contains("  1  ( 17%)"),
            "{text}"
        );
        assert!(
            text.contains("In Review") && text.contains("  0  (  0%)"),
            "{text}"
        );
        assert!(
            text.contains("Done") && text.contains("  2  ( 33%)"),
            "{text}"
        );
    }

    #[test]
    fn status_bar_survives_narrow_widths() {
        let (_repo, dashboard, _id) = setup_with_tasks();
        let backend = TestBackend::new(12, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| dashboard.render(frame, frame.area(), &ui()))
            .unwrap();
    }

    #[test]
    fn activity_sparkline_sits_beside_the_gauge_when_wide_enough() {
        let (_repo, dashboard, _) = setup_with_tasks();
        let wide = render_text(&dashboard);
        assert!(wide.contains("14 days"), "{wide}");
        assert!(wide.contains("2/6 tasks"), "{wide}");

        let backend = TestBackend::new(40, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| dashboard.render(frame, frame.area(), &ui()))
            .unwrap();
        let narrow = buffer_to_string(terminal.backend().buffer());
        assert!(!narrow.contains("14 days"));
        assert!(
            narrow.contains("tasks ("),
            "gauge label must stay: {narrow}"
        );
    }

    #[test]
    fn gauge_shows_zero_percent_when_no_tasks() {
        let repo = Arc::new(StubRepository::default());
        let project_id = repo.create_project("Empty", "", None).unwrap().id.unwrap();
        let mut dashboard = ProjectDashboard::new(repo.clone());
        dashboard.set_project_id(project_id);
        dashboard.init().unwrap();
        assert!(render_text(&dashboard).contains("0/0 tasks (0%)"));
    }

    #[test]
    fn enter_opens_selected_version() {
        let (_repo, mut dashboard, project_id) = setup_with_tasks();
        let version_id = dashboard.versions()[0].version.id.unwrap();
        let action = dashboard.handle_event(&key_event(KeyCode::Enter));
        assert_eq!(
            action,
            Some(Action::Navigate(Screen::VersionDashboard {
                project_id,
                version_id,
            }))
        );
    }

    #[test]
    fn c_opens_new_version_form() {
        let (_repo, mut dashboard, project_id) = setup_with_tasks();
        let action = dashboard.handle_event(&key_event(KeyCode::Char('c')));
        assert_eq!(
            action,
            Some(Action::Navigate(Screen::VersionForm {
                project_id,
                version_id: None,
            }))
        );
    }

    #[test]
    fn v_opens_edit_version_form_for_selected_version() {
        let (_repo, mut dashboard, project_id) = setup_with_tasks();
        let version_id = dashboard.versions()[0].version.id.unwrap();
        let action = dashboard.handle_event(&key_event(KeyCode::Char('v')));
        assert_eq!(
            action,
            Some(Action::Navigate(Screen::VersionForm {
                project_id,
                version_id: Some(version_id),
            }))
        );
    }

    #[test]
    fn v_does_nothing_without_versions() {
        let repo = Arc::new(StubRepository::default());
        let project_id = repo.create_project("Empty", "", None).unwrap().id.unwrap();
        let mut dashboard = ProjectDashboard::new(repo.clone());
        dashboard.set_project_id(project_id);
        dashboard.init().unwrap();
        repo.delete_version(dashboard.versions()[0].version.id.unwrap())
            .unwrap();
        dashboard.refresh().unwrap();
        assert!(dashboard.versions().is_empty());

        let action = dashboard.handle_event(&key_event(KeyCode::Char('v')));
        assert_eq!(action, None);
    }

    #[test]
    fn e_opens_project_edit_form() {
        let (_repo, mut dashboard, project_id) = setup_with_tasks();
        let action = dashboard.handle_event(&key_event(KeyCode::Char('e')));
        assert_eq!(
            action,
            Some(Action::Navigate(Screen::ProjectForm {
                project_id: Some(project_id),
            }))
        );
    }

    #[test]
    fn j_and_k_move_version_selection_and_clamp() {
        let (_repo, mut dashboard, _id) = setup_with_tasks();
        dashboard.handle_event(&key_event(KeyCode::Char('j')));
        assert_eq!(dashboard.selected_version(), 1);
        dashboard.handle_event(&key_event(KeyCode::Char('j')));
        assert_eq!(dashboard.selected_version(), 1);
        dashboard.handle_event(&key_event(KeyCode::Char('k')));
        dashboard.handle_event(&key_event(KeyCode::Char('k')));
        assert_eq!(dashboard.selected_version(), 0);
    }

    #[test]
    fn d_then_y_emits_delete_version() {
        let (_repo, mut dashboard, _id) = setup_with_tasks();
        let version_id = dashboard.versions()[0].version.id.unwrap();
        dashboard.handle_event(&key_event(KeyCode::Char('d')));
        assert!(dashboard.is_confirming_delete());
        let action = dashboard.handle_event(&key_event(KeyCode::Char('y')));
        assert_eq!(action, Some(Action::DeleteVersion { version_id }));
        assert!(!dashboard.is_confirming_delete());
    }

    #[test]
    fn d_then_n_cancels_delete() {
        let (_repo, mut dashboard, _id) = setup_with_tasks();
        dashboard.handle_event(&key_event(KeyCode::Char('d')));
        let action = dashboard.handle_event(&key_event(KeyCode::Char('n')));
        assert_eq!(action, None);
        assert!(!dashboard.is_confirming_delete());
    }

    #[test]
    fn d_then_other_key_keeps_confirming_delete() {
        let (_repo, mut dashboard, _id) = setup_with_tasks();
        dashboard.handle_event(&key_event(KeyCode::Char('d')));
        let action = dashboard.handle_event(&key_event(KeyCode::Char('x')));
        assert_eq!(action, None);
        assert!(dashboard.is_confirming_delete());
    }

    #[test]
    fn r_cycles_selected_version_status() {
        let (_repo, mut dashboard, _id) = setup_with_tasks();
        let row = dashboard.versions()[0].version.clone();
        let action = dashboard.handle_event(&key_event(KeyCode::Char('r')));
        assert_eq!(
            action,
            Some(Action::SaveVersion {
                version_id: row.id,
                project_id: row.project_id,
                name: row.name,
                description: row.description,
                status: VersionStatus::Released,
            })
        );
    }

    #[test]
    fn esc_returns_to_project_list() {
        let (_repo, mut dashboard, _id) = setup_with_tasks();
        let action = dashboard.handle_event(&key_event(KeyCode::Esc));
        assert_eq!(action, Some(Action::Navigate(Screen::ProjectList)));
    }

    #[test]
    fn q_key_emits_quit_action() {
        let (_repo, mut dashboard, _id) = setup_with_tasks();
        assert_eq!(
            dashboard.handle_event(&key_event(KeyCode::Char('q'))),
            Some(Action::Quit)
        );
    }

    #[test]
    fn empty_project_shows_create_hint() {
        let repo = Arc::new(StubRepository::default());
        let project_id = repo.create_project("Empty", "", None).unwrap().id.unwrap();
        let mut dashboard = ProjectDashboard::new(repo.clone());
        dashboard.set_project_id(project_id);
        dashboard.init().unwrap();
        // The default version exists, so the list is never empty for a fresh project.
        assert_eq!(dashboard.versions().len(), 1);
        repo.delete_version(dashboard.versions()[0].version.id.unwrap())
            .unwrap();
        dashboard.refresh().unwrap();
        let text = render_text(&dashboard);
        assert!(text.contains("No versions yet"), "{text}");
        assert!(text.contains("Press c to create one."), "{text}");
    }

    #[test]
    fn dashboard_with_versions_snapshot() {
        let (_repo, dashboard, _id) = setup_with_tasks();
        insta::assert_snapshot!(render_to_string(&dashboard, 70, 30));
    }

    #[test]
    fn long_versions_list_scrolls_to_selected_version() {
        let repo = Arc::new(StubRepository::default());
        let project_id = repo.create_project("Alpha", "", None).unwrap().id.unwrap();
        for i in 0..12 {
            repo.create_version(project_id, &format!("Ver{i:02}"), "")
                .unwrap();
        }
        let mut dashboard = ProjectDashboard::new(repo);
        dashboard.set_project_id(project_id);
        dashboard.init().unwrap();

        let first = dashboard.versions()[0].version.name.clone();
        let last_index = dashboard.versions().len() - 1;
        let last = dashboard.versions()[last_index].version.name.clone();

        let before = render_to_string(&dashboard, 60, 24);
        assert!(before.contains(&first));
        assert!(!before.contains(&last));

        for _ in 0..last_index {
            dashboard.handle_event(&key_event(KeyCode::Down));
        }
        assert_eq!(dashboard.selected_version(), last_index);
        let after = render_to_string(&dashboard, 60, 24);
        assert!(after.contains(&last), "selection not visible:\n{after}");
        assert!(
            !after.contains(&first),
            "first version should have scrolled out:\n{after}"
        );
    }

    #[test]
    fn dashboard_keybindings_match_spec() {
        let keys: Vec<(KeyCode, &str)> = ProjectDashboard::KEYBINDINGS
            .iter()
            .map(|(event, label)| (event.code, *label))
            .collect();
        assert!(keys.contains(&(KeyCode::Char('c'), "New Version")));
        assert!(keys.contains(&(KeyCode::Char('v'), "Edit Version")));
        assert!(keys.contains(&(KeyCode::Char('r'), "Cycle Status")));
        assert!(keys.contains(&(KeyCode::Char('e'), "Edit Project")));
        assert!(keys.contains(&(KeyCode::Char('d'), "Delete")));
        assert!(keys.contains(&(KeyCode::PageDown, "Scroll description")));
        assert!(keys.contains(&(KeyCode::PageUp, "Scroll description")));
    }

    #[test]
    fn page_keys_scroll_long_project_description() {
        let repo = Arc::new(StubRepository::default());
        let description = (0..30)
            .map(|i| format!("line{i:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let project_id = repo
            .create_project("Alpha", &description, None)
            .unwrap()
            .id
            .unwrap();
        let mut dashboard = ProjectDashboard::new(repo);
        dashboard.set_project_id(project_id);
        dashboard.init().unwrap();

        let top = render_to_string(&dashboard, 60, 24);
        assert!(top.contains("line00") && top.contains("line01"));

        dashboard.handle_event(&key_event(KeyCode::PageDown));
        let scrolled = render_to_string(&dashboard, 60, 24);
        assert!(
            !scrolled.contains("line00"),
            "description did not scroll:\n{scrolled}"
        );
        assert!(scrolled.contains("line02"));

        for _ in 0..20 {
            dashboard.handle_event(&key_event(KeyCode::PageDown));
        }
        let end = render_to_string(&dashboard, 60, 24);
        assert!(end.contains("line29"));
    }

    #[test]
    fn task_counts_is_empty_for_no_tasks() {
        assert_eq!(TaskCounts::of(&[]), TaskCounts::default());
    }
}
