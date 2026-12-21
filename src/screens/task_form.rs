// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
use std::collections::HashSet;
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    widgets::{Block, Borders, Paragraph, Wrap},
};
use ratatui_textarea::{CursorMove, TextArea};

use crate::application;
use crate::application::assistant::{FormDraft, FormKind, Proposal};
use crate::db::repository::Repository;
use crate::domain::task::{Priority, Status, Task, TaskNote};
use crate::domain::task_description::{compose_description, split_description};
use crate::screens::components::badge::Badge;
use crate::screens::components::empty_state::hint_empty_state;
use crate::screens::components::fields::{
    field_cursor_x, render_description_field, render_field, render_readonly_field,
};
use crate::screens::components::form::{
    TextTarget, handle_text_keys, is_submit, key_press, next_field, render_form_frame,
};
use crate::screens::components::keys::{ctrl, key};
use crate::screens::components::popup::{centered_rect_percent, render_popup_scaffold};
use crate::screens::components::scroll::{
    ListScroll, TextScroll, render_scrollbar, wrapped_line_count,
};
use crate::screens::{Action, Component, Screen, UiContext};

pub struct TaskForm {
    repo: Arc<dyn Repository>,
    /// Project that owns `version_id`, resolved from the version on init.
    project_id: i64,
    /// Version the task belongs to (set by the screen that opens the form).
    version_id: i64,
    task_id: Option<i64>,
    name: String,
    description: TextArea<'static>,
    status: Status,
    priority: Priority,
    available_tasks: Vec<Task>,
    selected_deps: HashSet<i64>,
    notes: Vec<TaskNote>,
    new_note: String,
    active_field: u8,
    error: Option<String>,
    return_to: Screen,
    show_dep_popup: bool,
    dep_filter: String,
    popup_selected: usize,
    dep_original_selection: HashSet<i64>,
    popup_filtered_tasks: Vec<Task>,
    popup_scroll: ListScroll,
    deps_scroll: TextScroll,
    notes_scroll: TextScroll,
}

impl TaskForm {
    pub const KEYBINDINGS: &[(KeyEvent, &'static str)] = &[
        (ctrl('s'), "Submit"),
        (ctrl('a'), "Assist"),
        (key(KeyCode::Esc), "Cancel"),
        (key(KeyCode::PageDown), "Scroll deps/notes"),
        (key(KeyCode::PageUp), "Scroll deps/notes"),
    ];

    pub fn new(repo: Arc<dyn Repository>) -> Self {
        Self {
            repo,
            project_id: 0,
            version_id: 0,
            task_id: None,
            name: String::new(),
            description: TextArea::default(),
            status: Status::Todo,
            priority: Priority::Medium,
            available_tasks: Vec::new(),
            selected_deps: HashSet::new(),
            notes: Vec::new(),
            new_note: String::new(),
            active_field: 0,
            error: None,
            return_to: Screen::ProjectDashboard { project_id: 0 },
            show_dep_popup: false,
            dep_filter: String::new(),
            popup_selected: 0,
            dep_original_selection: HashSet::new(),
            popup_filtered_tasks: Vec::new(),
            popup_scroll: ListScroll::new(),
            deps_scroll: TextScroll::new(),
            notes_scroll: TextScroll::new(),
        }
    }

    pub fn set_version_id(&mut self, version_id: i64) {
        self.version_id = version_id;
    }

    pub fn set_task_id(&mut self, task_id: Option<i64>) {
        self.task_id = task_id;
    }

    pub fn set_return_to(&mut self, screen: &Screen) {
        self.return_to = screen.clone();
    }

    pub fn return_to(&self) -> &Screen {
        &self.return_to
    }

    pub fn notes(&self) -> &[TaskNote] {
        &self.notes
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn description(&self) -> &TextArea<'static> {
        &self.description
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn priority(&self) -> Priority {
        self.priority
    }

    pub fn new_note(&self) -> &str {
        &self.new_note
    }

    pub fn active_field(&self) -> u8 {
        self.active_field
    }

    pub fn show_dep_popup(&self) -> bool {
        self.show_dep_popup
    }

    pub fn selected_deps(&self) -> &HashSet<i64> {
        &self.selected_deps
    }

    /// The values the user already typed, for the assistant prompt.
    pub fn draft(&self) -> FormDraft {
        FormDraft {
            kind: Some(FormKind::Task),
            project_id: Some(self.project_id),
            version_id: Some(self.version_id),
            task_id: self.task_id,
            name: self.name.clone(),
            description: self.description.lines().join("\n"),
            status: Some(self.status.as_str().to_string()),
            priority: Some(self.priority),
            depends_on_ids: self.selected_deps.iter().copied().collect(),
            ..FormDraft::default()
        }
    }

    /// Copies the accepted fields into the form. Task sections are merged with
    /// the current description so a proposal only rewrites what it names.
    pub fn apply_proposal(&mut self, proposal: &Proposal) -> bool {
        let Proposal::Task {
            name,
            context,
            requirements,
            benefits,
            priority,
            depends_on,
            ..
        } = proposal
        else {
            return false;
        };
        if let Some(name) = name {
            self.name.clone_from(name);
        }
        if context.is_some() || requirements.is_some() || benefits.is_some() {
            let mut sections = split_description(&self.description.lines().join("\n"));
            if let Some(context) = context {
                sections.context.clone_from(context);
            }
            if let Some(requirements) = requirements {
                sections.requirements.clone_from(requirements);
            }
            if let Some(benefits) = benefits {
                sections.benefits.clone_from(benefits);
            }
            let mut textarea = TextArea::default();
            textarea.insert_str(compose_description(
                &sections.context,
                &sections.requirements,
                &sections.benefits,
            ));
            textarea.move_cursor(CursorMove::Jump(0, 0));
            self.description = textarea;
        }
        if let Some(priority) = priority {
            self.priority = *priority;
        }
        if let Some(depends_on) = depends_on {
            self.selected_deps = depends_on.iter().copied().collect();
        }
        true
    }

    fn handle_popup_event(&mut self, code: &KeyCode) -> Option<Action> {
        match code {
            KeyCode::Esc => {
                self.selected_deps = self.dep_original_selection.clone();
                self.show_dep_popup = false;
            }
            KeyCode::Enter => {
                self.show_dep_popup = false;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if self.popup_selected > 0 {
                    self.popup_selected -= 1;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.popup_selected + 1 < self.popup_filtered_tasks.len() {
                    self.popup_selected += 1;
                }
            }
            KeyCode::Char(' ') => {
                if let Some(task) = self.popup_filtered_tasks.get(self.popup_selected)
                    && let Some(task_id) = task.id
                {
                    if self.selected_deps.contains(&task_id) {
                        self.selected_deps.remove(&task_id);
                    } else {
                        self.selected_deps.insert(task_id);
                    }
                }
            }
            KeyCode::Backspace => {
                self.dep_filter.pop();
                self.recompute_filtered_tasks();
            }
            KeyCode::Char(c) => {
                self.dep_filter.push(*c);
                self.recompute_filtered_tasks();
            }
            _ => {}
        }
        None
    }

    fn recompute_filtered_tasks(&mut self) {
        let filter_lower = self.dep_filter.to_lowercase();
        self.popup_filtered_tasks = self
            .available_tasks
            .iter()
            .filter(|t| {
                if let Some(id) = t.id
                    && let Some(task_id) = self.task_id
                {
                    if task_id == id {
                        return false;
                    }
                    // Fail-safe fallback: if the cycle check cannot be run,
                    // hide the candidate instead of offering a dependency that
                    // might be rejected (or, worse, accepted).
                    if application::dependencies::would_create_cycle(
                        self.repo.as_ref(),
                        task_id,
                        id,
                    )
                    .unwrap_or(true)
                    {
                        return false;
                    }
                }
                t.name.to_lowercase().contains(&filter_lower)
            })
            .cloned()
            .collect();
        if self.popup_selected >= self.popup_filtered_tasks.len() {
            self.popup_selected = self.popup_filtered_tasks.len().saturating_sub(1);
        }
    }
}

impl TaskForm {
    /// Ctrl+S: rejects an empty name, otherwise emits `SaveTask`.
    fn submit(&mut self) -> Option<Action> {
        if self.name.trim().is_empty() {
            self.error = Some("Task name cannot be empty".to_string());
            return None;
        }
        Some(Action::SaveTask {
            task_id: self.task_id,
            version_id: self.version_id,
            name: self.name.clone(),
            description: self.description.lines().join("\n"),
            status: self.status,
            priority: self.priority,
            depends_on_ids: self.selected_deps.iter().copied().collect(),
        })
    }

    /// PageUp/PageDown scroll the dependency or notes list when it is focused.
    fn scroll_focused_section(&self, up: bool) {
        let scroll = match self.active_field {
            4 => &self.deps_scroll,
            5 => &self.notes_scroll,
            _ => return,
        };
        if up {
            scroll.page_up();
        } else {
            scroll.page_down();
        }
    }

    /// Enter opens the dependency picker on field 4 and saves the typed note
    /// on field 5. On the other fields it behaves as an editing key.
    fn handle_enter(&mut self) -> Option<Action> {
        match self.active_field {
            4 => {
                self.dep_original_selection = self.selected_deps.clone();
                self.dep_filter.clear();
                self.popup_selected = 0;
                self.recompute_filtered_tasks();
                self.show_dep_popup = true;
                None
            }
            5 => match self.task_id {
                Some(task_id) if !self.new_note.trim().is_empty() => Some(Action::AddTaskNote {
                    task_id,
                    content: self.new_note.clone(),
                }),
                _ => None,
            },
            _ => {
                self.handle_field_key(KeyCode::Enter);
                None
            }
        }
    }

    /// Routes a key to the focused field. Status and priority cycle with
    /// ←/→ or h/l, the text fields take the key as editing input, and the
    /// dependency field takes no keys here.
    fn handle_field_key(&mut self, code: KeyCode) {
        match (self.active_field, code) {
            (2, KeyCode::Left | KeyCode::Char('h')) => self.status = self.status.previous(),
            (2, KeyCode::Right | KeyCode::Char('l')) => self.status = self.status.next(),
            (3, KeyCode::Left | KeyCode::Char('h')) => self.priority = self.priority.previous(),
            (3, KeyCode::Right | KeyCode::Char('l')) => self.priority = self.priority.next(),
            (0, _) => {
                handle_text_keys(TextTarget::Line(&mut self.name), code);
            }
            (1, _) => {
                handle_text_keys(TextTarget::Area(&mut self.description), code);
            }
            (5, _) => {
                handle_text_keys(TextTarget::Line(&mut self.new_note), code);
            }
            _ => {}
        }
    }
}

impl Component for TaskForm {
    fn init(&mut self) -> anyhow::Result<()> {
        self.project_id =
            application::versions::get(self.repo.as_ref(), self.version_id)?.project_id;
        self.available_tasks = self
            .repo
            .list_tasks_by_version(self.version_id)?
            .into_iter()
            .filter(|t| t.id != self.task_id)
            .collect();
        if let Some(id) = self.task_id {
            let task = application::tasks::get(self.repo.as_ref(), id)?;
            self.name = task.name;
            self.description = TextArea::default();
            self.description.insert_str(&task.description);
            self.description.move_cursor(CursorMove::Jump(0, 0));
            self.status = task.status;
            self.priority = task.priority;
            self.selected_deps = application::dependencies::list(self.repo.as_ref(), id)?
                .into_iter()
                .collect();
            self.notes = application::notes::list(self.repo.as_ref(), id)?;
        } else {
            self.name.clear();
            self.description = TextArea::default();
            self.status = Status::Todo;
            self.priority = Priority::Medium;
            self.selected_deps.clear();
            self.notes.clear();
        }
        self.new_note.clear();
        self.active_field = 0;
        self.error = None;
        self.show_dep_popup = false;
        self.dep_filter.clear();
        self.popup_selected = 0;
        self.dep_original_selection.clear();
        self.popup_scroll.reset();
        self.deps_scroll.reset();
        self.notes_scroll.reset();
        self.recompute_filtered_tasks();
        Ok(())
    }

    fn refresh(&mut self) -> anyhow::Result<()> {
        self.available_tasks = self
            .repo
            .list_tasks_by_version(self.version_id)?
            .into_iter()
            .filter(|t| t.id != self.task_id)
            .collect();
        if let Some(id) = self.task_id {
            self.selected_deps = application::dependencies::list(self.repo.as_ref(), id)?
                .into_iter()
                .collect();
            self.notes = application::notes::list(self.repo.as_ref(), id)?;
        }
        self.recompute_filtered_tasks();
        Ok(())
    }

    fn keybindings(&self) -> &'static [(KeyEvent, &'static str)] {
        Self::KEYBINDINGS
    }

    fn handle_event(&mut self, event: &Event) -> Option<Action> {
        let (code, modifiers) = key_press(event)?;
        if code == KeyCode::Char('a') && modifiers == KeyModifiers::CONTROL {
            return Some(Action::AssistForm(self.draft()));
        }
        if is_submit(code, modifiers) {
            return self.submit();
        }
        if self.show_dep_popup {
            return self.handle_popup_event(&code);
        }
        match code {
            KeyCode::Esc => Some(Action::Navigate(self.return_to.clone())),
            KeyCode::Tab => {
                self.active_field = next_field(self.active_field, 6);
                None
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                self.scroll_focused_section(code == KeyCode::PageUp);
                None
            }
            KeyCode::Enter => self.handle_enter(),
            _ => {
                self.handle_field_key(code);
                None
            }
        }
    }

    fn render(&self, frame: &mut Frame, area: Rect, ui: &UiContext) {
        let title = if self.task_id.is_some() {
            "Edit Task"
        } else {
            "Create Task"
        };
        let inner = render_form_frame(frame, area, title, ui);

        let constraints = vec![
            Constraint::Length(3), // Name
            Constraint::Min(5),    // Description
            Constraint::Length(3), // Status
            Constraint::Length(3), // Priority
            Constraint::Min(2),    // Dependencies
            Constraint::Min(7),    // Notes (list + new-note input)
        ];
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints(constraints)
            .split(inner);

        render_field(
            frame,
            chunks[0],
            "Name *",
            &self.name,
            self.active_field == 0,
            self.error.as_deref(),
            ui,
        );

        render_description_field(
            frame,
            chunks[1],
            "Description",
            &self.description,
            self.active_field == 1,
            ui,
        );

        render_readonly_field(
            frame,
            chunks[2],
            "Status",
            self.status.label(),
            self.active_field == 2,
            ui,
        );
        render_readonly_field(
            frame,
            chunks[3],
            "Priority",
            self.priority.label(),
            self.active_field == 3,
            ui,
        );

        render_dependencies(self, frame, chunks[4], ui);
        let notes_chunks = render_notes(self, frame, chunks[5], ui);

        if self.active_field == 0 {
            let x = field_cursor_x(chunks[0], &self.name);
            let y = chunks[0].y + 1;
            frame.set_cursor_position((x, y));
        } else if self.active_field == 5 {
            let x = field_cursor_x(notes_chunks[1], &self.new_note);
            let y = notes_chunks[1].y + 1;
            frame.set_cursor_position((x, y));
        }

        if self.show_dep_popup {
            render_dep_popup(self, frame, area, ui);
        }
    }
}

fn render_notes(form: &TaskForm, frame: &mut Frame, area: Rect, ui: &UiContext) -> Vec<Rect> {
    let notes_style = if form.active_field == 5 {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    let count = form.notes.len();
    let title = format!("Notes ({count})");
    let block = Block::default()
        .title(title.as_str())
        .borders(Borders::ALL)
        .border_style(notes_style);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let notes_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(3)])
        .split(inner);

    let list_area = notes_chunks[0];
    if form.notes.is_empty() {
        form.notes_scroll.sync(0, list_area.height);
        hint_empty_state("No notes yet", ui).render(frame, list_area, ui);
    } else {
        let rows: Vec<String> = form
            .notes
            .iter()
            .map(|note| format!("{} - {}", note.created_at, note.content))
            .collect();
        let offset = form.notes_scroll.sync(
            wrapped_line_count(&rows.join("\n"), list_area.width),
            list_area.height,
        );
        let lines: Vec<ratatui::text::Line> =
            rows.into_iter().map(ratatui::text::Line::from).collect();
        let list = Paragraph::new(ratatui::text::Text::from(lines))
            .wrap(Wrap { trim: true })
            .scroll((offset, 0));
        frame.render_widget(list, list_area);
    }

    render_field(
        frame,
        notes_chunks[1],
        "New note",
        &form.new_note,
        form.active_field == 5,
        None,
        ui,
    );

    notes_chunks.to_vec()
}

fn render_dependencies(form: &TaskForm, frame: &mut Frame, area: Rect, ui: &UiContext) {
    let dep_style = if form.active_field == 4 {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    let count = form.selected_deps.len();
    let title = format!("Dependencies ({count} selected)");
    let block = Block::default()
        .title(title.as_str())
        .borders(Borders::ALL)
        .border_style(dep_style);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if form.selected_deps.is_empty() {
        let mut lines = vec![ratatui::text::Line::styled(
            "No dependencies",
            ui.muted_style(),
        )];
        if form.active_field == 4 {
            lines.push(ratatui::text::Line::from("[Enter: manage dependencies]"));
        }
        let offset = form.deps_scroll.sync(lines.len(), inner.height);
        let para = Paragraph::new(ratatui::text::Text::from(lines)).scroll((offset, 0));
        frame.render_widget(para, inner);
        return;
    }

    let selected_tasks: Vec<&Task> = form
        .available_tasks
        .iter()
        .filter(|t| t.id.is_some_and(|id| form.selected_deps.contains(&id)))
        .collect();

    let mut lines: Vec<ratatui::text::Line> = selected_tasks
        .iter()
        .map(|task| {
            let name = ratatui::text::Span::from(task.name.clone());
            let status = ratatui::text::Span::styled(
                format!(" [{}]", Badge::status(task.status, ui).text()),
                ui.status_style(task.status),
            );
            ratatui::text::Line::from(vec![name, status])
        })
        .collect();

    if form.active_field == 4 {
        lines.push(ratatui::text::Line::from("[Enter: manage dependencies]"));
    }

    let offset = form.deps_scroll.sync(lines.len(), inner.height);
    let para = Paragraph::new(ratatui::text::Text::from(lines)).scroll((offset, 0));
    frame.render_widget(para, inner);
}

fn render_dep_popup(form: &TaskForm, frame: &mut Frame, area: Rect, ui: &UiContext) {
    let popup_area = centered_rect_percent(60, area);
    let inner = render_popup_scaffold(frame, popup_area, "Manage Dependencies", ui);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(0)])
        .split(inner);

    let filter_block = Block::default().title("Filter").borders(Borders::ALL);
    let filter_text = if form.dep_filter.is_empty() {
        "Type to filter tasks..."
    } else {
        form.dep_filter.as_str()
    };
    let filter_para = Paragraph::new(filter_text).block(filter_block);
    frame.render_widget(filter_para, chunks[0]);

    if form.popup_filtered_tasks.is_empty() {
        hint_empty_state("No matching tasks", ui).render(frame, chunks[1], ui);
        return;
    }

    // Rows that fit in the list area; the selected row is kept visible.
    let list_area = chunks[1];
    let row_height = list_area.height as usize;
    let range = form.popup_scroll.visible_range(
        form.popup_filtered_tasks.len(),
        form.popup_selected,
        row_height,
    );

    let lines: Vec<ratatui::text::Line> = form.popup_filtered_tasks[range.clone()]
        .iter()
        .enumerate()
        .map(|(offset, task)| {
            let i = range.start + offset;
            let checked = task
                .id
                .map(|id| form.selected_deps.contains(&id))
                .unwrap_or(false);
            let marker = if checked { "[x]" } else { "[ ]" };
            let name = ratatui::text::Span::from(format!("{} {}", marker, task.name));
            let status = ratatui::text::Span::styled(
                format!(" [{}]", Badge::status(task.status, ui).text()),
                ui.status_style(task.status),
            );
            let mut line = ratatui::text::Line::from(vec![name, status]);
            if i == form.popup_selected {
                line = line.style(ui.selection_style());
            }
            line
        })
        .collect();

    let list_para = Paragraph::new(ratatui::text::Text::from(lines));
    frame.render_widget(list_para, list_area);

    // Scrollbar on the list's right edge when the picker overflows.
    if row_height > 0 && list_area.width > 0 {
        let track = Rect::new(
            list_area.x + list_area.width - 1,
            list_area.y,
            1,
            row_height as u16,
        );
        render_scrollbar(
            frame,
            track,
            form.popup_filtered_tasks.len(),
            row_height,
            range.start,
        );
    }
}

#[cfg(test)]
mod tests {
    use crate::db::repository::RepositoryPolicy;
    use std::sync::Arc;

    use crossterm::event::KeyCode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::db::repository::{
        DependencyRepository, NoteRepository, ProjectRepository, TaskRepository,
    };
    use crate::db::stub::StubRepository;
    use crate::domain::task::{Priority, Status};
    use crate::screens::test_utils::{
        buffer_to_string, char_event, ctrl_s_event, key_event, render_to_string,
    };
    use crate::screens::{Component, Screen};
    use ratatui::buffer::Buffer;

    use super::*;

    fn setup() -> (Arc<StubRepository>, TaskForm, i64) {
        let repo = Arc::new(StubRepository::default());
        let project = repo.create_project("Alpha", "", None).unwrap();
        let project_id = project.id.unwrap();
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(repo.default_version_id(project_id).unwrap());
        form.init().unwrap();
        (repo, form, project_id)
    }

    #[test]
    fn defaults_are_set_on_init() {
        let (_repo, form, _id) = setup();
        assert_eq!(form.status, Status::Todo);
        assert_eq!(form.priority, Priority::Medium);
        assert!(form.name.is_empty());
        assert!(form.description.is_empty());
        assert!(form.selected_deps.is_empty());
        assert_eq!(form.active_field, 0);
        assert!(form.error.is_none());
    }

    #[test]
    fn empty_name_shows_validation_error() {
        let (_repo, mut form, _id) = setup();
        let action = form.handle_event(&ctrl_s_event());
        assert_eq!(action, None);
        assert_eq!(form.error, Some("Task name cannot be empty".to_string()));
    }

    #[test]
    fn valid_submit_emits_save_task_action() {
        let (_repo, mut form, project_id) = setup();
        form.handle_event(&char_event('T'));
        form.handle_event(&char_event('a'));
        form.handle_event(&char_event('s'));
        form.handle_event(&char_event('k'));
        form.handle_event(&key_event(KeyCode::Tab));
        form.handle_event(&char_event('D'));
        form.handle_event(&key_event(KeyCode::Tab));
        form.handle_event(&key_event(KeyCode::Right)); // status Todo -> InProgress
        form.handle_event(&key_event(KeyCode::Tab));
        form.handle_event(&key_event(KeyCode::Right)); // priority Medium -> High
        let action = form.handle_event(&ctrl_s_event());
        assert_eq!(
            action,
            Some(Action::SaveTask {
                task_id: None,
                version_id: _repo.default_version_id(project_id).unwrap(),
                name: "Task".to_string(),
                description: "D".to_string(),
                status: Status::InProgress,
                priority: Priority::High,
                depends_on_ids: vec![],
            })
        );
    }

    #[test]
    fn edit_mode_pre_populates_from_repo() {
        let (repo, _form, project_id) = setup();
        let task = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Auth",
                "secret",
                Status::InProgress,
                Priority::High,
            )
            .unwrap();
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(repo.default_version_id(project_id).unwrap());
        form.set_task_id(task.id);
        form.init().unwrap();

        assert_eq!(form.name, "Auth");
        assert_eq!(form.description.lines(), ["secret"]);
        assert_eq!(form.status, Status::InProgress);
        assert_eq!(form.priority, Priority::High);
    }

    #[test]
    fn enter_in_edit_emits_save_with_task_id() {
        let (repo, _form, project_id) = setup();
        let task = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Auth",
                "",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap();
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(repo.default_version_id(project_id).unwrap());
        form.set_task_id(task.id);
        form.init().unwrap();
        form.handle_event(&char_event('V'));
        let action = form.handle_event(&ctrl_s_event());
        assert_eq!(
            action,
            Some(Action::SaveTask {
                task_id: task.id,
                version_id: repo.default_version_id(project_id).unwrap(),
                name: "AuthV".to_string(),
                description: "".to_string(),
                status: Status::Todo,
                priority: Priority::Medium,
                depends_on_ids: vec![],
            })
        );
    }

    #[test]
    fn title_shows_edit_when_task_id_set() {
        let (repo, _form, project_id) = setup();
        let task = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Auth",
                "",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap();
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(repo.default_version_id(project_id).unwrap());
        form.set_task_id(task.id);
        form.init().unwrap();

        let backend = TestBackend::new(60, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| form.render(frame, frame.area(), &UiContext::default()))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let text = buffer_to_string(&buffer);
        assert!(text.contains("Edit Task"));
    }

    #[test]
    fn task_form_edit_mode_snapshot() {
        let (repo, _form, project_id) = setup();
        let task = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Auth",
                "desc",
                Status::InProgress,
                Priority::High,
            )
            .unwrap();
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(repo.default_version_id(project_id).unwrap());
        form.set_task_id(task.id);
        form.init().unwrap();
        insta::assert_snapshot!(render_to_string(&form, 60, 28));
    }

    #[test]
    fn back_emits_navigate_without_saving() {
        let (_repo, mut form, project_id) = setup();
        form.set_return_to(&Screen::ProjectDashboard { project_id });
        form.handle_event(&char_event('x'));
        let action = form.handle_event(&key_event(KeyCode::Esc));
        assert_eq!(
            action,
            Some(Action::Navigate(Screen::ProjectDashboard { project_id }))
        );
    }

    #[test]
    fn esc_returns_to_return_to_screen() {
        let (_repo, mut form, project_id) = setup();
        form.set_return_to(&Screen::VersionDashboard {
            project_id,
            version_id: _repo.default_version_id(project_id).unwrap(),
        });
        let action = form.handle_event(&key_event(KeyCode::Esc));
        assert_eq!(
            action,
            Some(Action::Navigate(Screen::VersionDashboard {
                project_id,
                version_id: _repo.default_version_id(project_id).unwrap(),
            }))
        );
    }

    #[test]
    fn form_renders_all_fields() {
        let (_repo, form, _id) = setup();
        let backend = TestBackend::new(60, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| form.render(frame, frame.area(), &UiContext::default()))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let text = buffer_to_string(&buffer);
        assert!(text.contains("Create Task"));
        assert!(text.contains("Name"));
        assert!(text.contains("Description"));
        assert!(text.contains("Status"));
        assert!(text.contains("Priority"));
        assert!(text.contains("Dependencies"));
    }

    #[test]
    fn error_is_rendered() {
        let (_repo, mut form, _id) = setup();
        form.handle_event(&ctrl_s_event());
        let backend = TestBackend::new(60, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| form.render(frame, frame.area(), &UiContext::default()))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let text = buffer_to_string(&buffer);
        assert!(text.contains("Task name cannot be empty"));
    }

    #[test]
    fn task_form_default_snapshot() {
        let (_repo, form, _id) = setup();
        insta::assert_snapshot!(render_to_string(&form, 60, 28));
    }

    #[test]
    fn task_form_with_error_snapshot() {
        let (_repo, mut form, _id) = setup();
        form.handle_event(&ctrl_s_event());
        insta::assert_snapshot!(render_to_string(&form, 60, 28));
    }

    #[test]
    fn applying_a_proposal_merges_sections_and_sets_priority_and_dependencies() {
        let (repo, mut form, project_id) = setup();
        let version_id = form.version_id;
        form.name = "Manual".to_string();
        form.description = ratatui_textarea::TextArea::default();
        form.description
            .insert_str("## Context\n\nOld context\n\n## Benefits\n\nOld benefit");
        let dependency = repo
            .create_task(
                project_id,
                version_id,
                "Dependency",
                "",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap()
            .id
            .unwrap();
        let proposal = crate::application::assistant::Proposal::Task {
            summary: None,
            name: Some("Better".to_string()),
            context: Some("New context".to_string()),
            requirements: Some("- one".to_string()),
            benefits: None,
            priority: Some(Priority::High),
            depends_on: Some(vec![dependency]),
        };
        assert!(form.apply_proposal(&proposal));
        assert_eq!(form.name, "Better");
        assert_eq!(form.priority, Priority::High);
        assert_eq!(form.selected_deps, HashSet::from([dependency]));
        let sections = crate::domain::task_description::split_description(
            &form.description.lines().join("\n"),
        );
        assert_eq!(sections.context, "New context");
        assert_eq!(sections.requirements, "- one");
        assert_eq!(sections.benefits, "Old benefit");
    }

    #[test]
    fn keybindings_match_spec() {
        let keys: Vec<(KeyCode, &str)> = TaskForm::KEYBINDINGS
            .iter()
            .map(|(event, label)| (event.code, *label))
            .collect();
        assert_eq!(
            keys,
            vec![
                (KeyCode::Char('s'), "Submit"),
                (KeyCode::Char('a'), "Assist"),
                (KeyCode::Esc, "Cancel"),
                (KeyCode::PageDown, "Scroll deps/notes"),
                (KeyCode::PageUp, "Scroll deps/notes"),
            ]
        );
    }

    #[test]
    fn popup_state_resets_on_init() {
        let (_repo, form, _id) = setup();
        assert!(!form.show_dep_popup);
        assert!(form.dep_filter.is_empty());
        assert_eq!(form.popup_selected, 0);
        assert!(form.dep_original_selection.is_empty());
        assert!(form.popup_filtered_tasks.is_empty());
    }

    #[test]
    fn refresh_after_add_task_note_preserves_form_state() {
        let (repo, mut form, project_id) = setup();
        let task = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Task",
                "desc",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap();
        let task_id = task.id.unwrap();
        form.set_task_id(Some(task_id));
        form.init().unwrap();

        // Simulate user edits and transient UI state.
        form.name.push_str(" edited");
        form.description = TextArea::default();
        form.description.insert_str("desc more");
        form.status = Status::InProgress;
        form.priority = Priority::High;
        form.active_field = 4;
        form.new_note.push_str("draft note");

        // Add a dependency and open the popup.
        let dep = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Dep",
                "",
                Status::Todo,
                Priority::Low,
            )
            .unwrap();
        let dep_id = dep.id.unwrap();
        repo.add_dependency(task_id, dep_id).unwrap();
        form.refresh().unwrap();
        form.dep_original_selection = form.selected_deps.clone();
        form.dep_filter.push('D');
        form.recompute_filtered_tasks();
        form.show_dep_popup = true;

        // Add a note to the repo (the side effect of AddTaskNote).
        repo.add_task_note(task_id, "My note").unwrap();

        // Refresh must reload only data, leaving the transient state intact.
        form.refresh().unwrap();

        assert_eq!(form.notes.len(), 1);
        assert_eq!(form.notes[0].content, "My note");
        assert_eq!(form.name, "Task edited");
        assert_eq!(form.description.lines(), ["desc more"]);
        assert_eq!(form.status, Status::InProgress);
        assert_eq!(form.priority, Priority::High);
        assert_eq!(form.active_field, 4);
        assert_eq!(form.new_note, "draft note");
        assert!(form.show_dep_popup);
        assert_eq!(form.dep_filter, "D");
        assert!(form.selected_deps.contains(&dep_id));
        assert!(
            form.popup_filtered_tasks
                .iter()
                .any(|t| t.id == Some(dep_id))
        );
    }

    #[test]
    fn popup_opens_on_enter_at_field_4() {
        let (repo, mut form, project_id) = setup();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "Dep",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        form.init().unwrap();
        form.active_field = 4;
        let action = form.handle_event(&key_event(KeyCode::Enter));
        assert_eq!(action, None);
        assert!(form.show_dep_popup);
        assert_eq!(form.popup_filtered_tasks.len(), 1);
        assert_eq!(form.popup_filtered_tasks[0].name, "Dep");
    }

    #[test]
    fn popup_dependency_list_uses_canonical_status_style() {
        let (repo, mut form, project_id) = setup();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "Dep",
            "",
            Status::InProgress,
            Priority::Low,
        )
        .unwrap();
        form.init().unwrap();
        form.active_field = 4;
        form.handle_event(&key_event(KeyCode::Enter));

        let backend = TestBackend::new(60, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| form.render(frame, frame.area(), &UiContext::default()))
            .unwrap();
        let buffer = terminal.backend().buffer();

        let badge_style = find_status_badge_style(buffer, "In Progress");
        assert_eq!(
            badge_style.fg,
            Some(UiContext::default().theme().status_in_progress),
            "the badge must use the theme's in-progress color"
        );
    }

    #[test]
    fn popup_escape_restores_original_selection() {
        let (repo, mut form, project_id) = setup();
        let dep = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Dep",
                "",
                Status::Todo,
                Priority::Low,
            )
            .unwrap();
        let dep_id = dep.id.unwrap();
        form.init().unwrap();
        form.active_field = 4;
        form.handle_event(&key_event(KeyCode::Enter));
        form.handle_event(&char_event(' '));
        assert!(form.selected_deps.contains(&dep_id));
        let action = form.handle_event(&key_event(KeyCode::Esc));
        assert_eq!(action, None);
        assert!(!form.show_dep_popup);
        assert!(!form.selected_deps.contains(&dep_id));
    }

    #[test]
    fn popup_enter_confirms_selection() {
        let (repo, mut form, project_id) = setup();
        let dep = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Dep",
                "",
                Status::Todo,
                Priority::Low,
            )
            .unwrap();
        let dep_id = dep.id.unwrap();
        form.init().unwrap();
        form.active_field = 4;
        form.handle_event(&key_event(KeyCode::Enter));
        form.handle_event(&char_event(' '));
        assert!(form.selected_deps.contains(&dep_id));
        let action = form.handle_event(&key_event(KeyCode::Enter));
        assert_eq!(action, None);
        assert!(!form.show_dep_popup);
        assert!(form.selected_deps.contains(&dep_id));
    }

    #[test]
    fn popup_space_toggles_selection() {
        let (repo, mut form, project_id) = setup();
        let dep = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Dep",
                "",
                Status::Todo,
                Priority::Low,
            )
            .unwrap();
        let dep_id = dep.id.unwrap();
        form.init().unwrap();
        form.active_field = 4;
        form.handle_event(&key_event(KeyCode::Enter));
        form.handle_event(&char_event(' '));
        assert!(form.selected_deps.contains(&dep_id));
        form.handle_event(&char_event(' '));
        assert!(!form.selected_deps.contains(&dep_id));
    }

    #[test]
    fn popup_jk_navigation() {
        let (repo, mut form, project_id) = setup();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "First",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "Second",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        form.init().unwrap();
        form.active_field = 4;
        form.handle_event(&key_event(KeyCode::Enter));
        assert_eq!(form.popup_selected, 0);
        form.handle_event(&char_event('j'));
        assert_eq!(form.popup_selected, 1);
        form.handle_event(&char_event('k'));
        assert_eq!(form.popup_selected, 0);
        form.handle_event(&key_event(KeyCode::Down));
        assert_eq!(form.popup_selected, 1);
        form.handle_event(&key_event(KeyCode::Up));
        assert_eq!(form.popup_selected, 0);
        // Clamp at top.
        form.handle_event(&char_event('k'));
        assert_eq!(form.popup_selected, 0);
        // Clamp at bottom.
        form.handle_event(&char_event('j'));
        form.handle_event(&char_event('j'));
        assert_eq!(form.popup_selected, 1);
    }

    #[test]
    fn popup_filter_narrows_list() {
        let (repo, mut form, project_id) = setup();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "Auth",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "API",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        form.init().unwrap();
        form.active_field = 4;
        form.handle_event(&key_event(KeyCode::Enter));
        form.handle_event(&char_event('a'));
        form.handle_event(&char_event('u'));
        assert_eq!(form.popup_filtered_tasks.len(), 1);
        assert_eq!(form.popup_filtered_tasks[0].name, "Auth");
    }

    #[test]
    fn popup_filter_empty_state() {
        let (repo, mut form, project_id) = setup();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "Auth",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        form.init().unwrap();
        form.active_field = 4;
        form.handle_event(&key_event(KeyCode::Enter));
        form.handle_event(&char_event('z'));
        assert!(form.popup_filtered_tasks.is_empty());
        let text = render_to_string(&form, 60, 28);
        assert!(text.contains("No matching tasks"));
    }

    #[test]
    fn popup_backspace_removes_char_and_refilters() {
        let (repo, mut form, project_id) = setup();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "Auth",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "API",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        form.init().unwrap();
        form.active_field = 4;
        form.handle_event(&key_event(KeyCode::Enter));
        // Type 'a' then 'p' — filter narrows to "API"
        form.handle_event(&char_event('a'));
        form.handle_event(&char_event('p'));
        assert_eq!(form.dep_filter, "ap");
        assert_eq!(form.popup_filtered_tasks.len(), 1);
        assert_eq!(form.popup_filtered_tasks[0].name, "API");
        // Backspace removes 'p' — filter narrows to "Auth" and "API" both
        form.handle_event(&key_event(KeyCode::Backspace));
        assert_eq!(form.dep_filter, "a");
        assert_eq!(form.popup_filtered_tasks.len(), 2);
        // Second backspace removes 'a' — filter is empty, all tasks shown
        form.handle_event(&key_event(KeyCode::Backspace));
        assert_eq!(form.dep_filter, "");
        assert_eq!(form.popup_filtered_tasks.len(), 2);
    }

    #[test]
    fn compact_dependencies_renders_selected_with_status() {
        let (repo, mut form, project_id) = setup();
        let dep = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Dep",
                "",
                Status::Done,
                Priority::Low,
            )
            .unwrap();
        let dep_id = dep.id.unwrap();
        form.init().unwrap();
        form.active_field = 4;
        form.selected_deps.insert(dep_id);
        let text = render_to_string(&form, 60, 28);
        assert!(text.contains("Dep"));
        assert!(text.contains("Done"));
        assert!(text.contains("[Enter: manage dependencies]"));
    }

    #[test]
    fn compact_dependencies_use_canonical_status_style() {
        let (repo, mut form, project_id) = setup();
        let dep = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Dep",
                "",
                Status::Todo,
                Priority::Low,
            )
            .unwrap();
        let dep_id = dep.id.unwrap();
        form.init().unwrap();
        form.active_field = 4;
        form.selected_deps.insert(dep_id);

        let backend = TestBackend::new(60, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| form.render(frame, frame.area(), &UiContext::default()))
            .unwrap();
        let buffer = terminal.backend().buffer();

        let badge_style = find_status_badge_style(buffer, "Todo");
        assert_eq!(
            badge_style.fg,
            Some(UiContext::default().theme().status_todo),
            "the badge must use the theme's todo color"
        );
    }

    fn find_status_badge_style(buffer: &Buffer, label: &str) -> ratatui::style::Style {
        let area = buffer.area();
        // The badge carries the status glyph before the label, e.g. `○ Todo`.
        let pattern = format!(
            "{} {label}",
            UiContext::default().status_icon(match label {
                "Todo" => Status::Todo,
                "In Progress" => Status::InProgress,
                "In Review" => Status::InReview,
                _ => Status::Done,
            })
        );
        for y in area.y..area.y + area.height {
            for x in area.x..area.x + area.width {
                let mut matched = true;
                for (i, ch) in pattern.chars().enumerate() {
                    let cx = x + i as u16;
                    if cx >= area.x + area.width || buffer[(cx, y)].symbol() != ch.to_string() {
                        matched = false;
                        break;
                    }
                }
                if matched {
                    return buffer[(x, y)].style();
                }
            }
        }
        panic!("status badge {pattern:?} not found in buffer");
    }

    #[test]
    fn compact_dependencies_renders_no_dependencies_placeholder() {
        let (_repo, form, _id) = setup();
        let text = render_to_string(&form, 60, 28);
        assert!(text.contains("No dependencies"));
    }

    #[test]
    fn notes_list_renders_existing_notes() {
        let (repo, _form, project_id) = setup();
        let task = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Auth",
                "",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap();
        let task_id = task.id.unwrap();
        repo.add_task_note(task_id, "First note").unwrap();
        repo.add_task_note(task_id, "Second note").unwrap();

        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(repo.default_version_id(project_id).unwrap());
        form.set_task_id(Some(task_id));
        form.init().unwrap();

        let text = render_to_string(&form, 60, 28);
        assert!(text.contains("Notes"));
        assert!(text.contains("First note"));
        assert!(text.contains("Second note"));
    }

    #[test]
    fn empty_notes_renders_placeholder() {
        let (repo, _form, project_id) = setup();
        let task = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Auth",
                "",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap();
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(repo.default_version_id(project_id).unwrap());
        form.set_task_id(task.id);
        form.init().unwrap();

        let text = render_to_string(&form, 60, 28);
        assert!(text.contains("No notes yet"));
    }

    #[test]
    fn enter_in_notes_field_emits_add_task_note() {
        let (repo, _form, project_id) = setup();
        let task = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Auth",
                "",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap();
        let task_id = task.id.unwrap();
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(repo.default_version_id(project_id).unwrap());
        form.set_task_id(Some(task_id));
        form.init().unwrap();
        form.active_field = 5;
        form.handle_event(&char_event('H'));
        form.handle_event(&char_event('i'));
        let action = form.handle_event(&key_event(KeyCode::Enter));
        assert_eq!(
            action,
            Some(Action::AddTaskNote {
                task_id,
                content: "Hi".to_string(),
            })
        );
    }

    #[test]
    fn empty_note_does_not_emit_action() {
        let (repo, _form, project_id) = setup();
        let task = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Auth",
                "",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap();
        let task_id = task.id.unwrap();
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(repo.default_version_id(project_id).unwrap());
        form.set_task_id(Some(task_id));
        form.init().unwrap();
        form.active_field = 5;
        let action = form.handle_event(&key_event(KeyCode::Enter));
        assert_eq!(action, None);
    }

    #[test]
    fn creating_task_cannot_add_note() {
        let (_repo, mut form, _project_id) = setup();
        form.active_field = 5;
        form.handle_event(&char_event('H'));
        let action = form.handle_event(&key_event(KeyCode::Enter));
        assert_eq!(action, None);
        assert_eq!(form.new_note, "H");
    }

    #[test]
    fn cycle_creating_task_excluded_from_popup() {
        let (repo, mut form, project_id) = setup();
        let a = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "A",
                "",
                Status::Todo,
                Priority::Low,
            )
            .unwrap();
        let b = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "B",
                "",
                Status::Todo,
                Priority::Low,
            )
            .unwrap();
        let a_id = a.id.unwrap();
        let b_id = b.id.unwrap();
        repo.add_dependency(b_id, a_id).unwrap();
        form.set_task_id(Some(a_id));
        form.init().unwrap();
        form.active_field = 4;
        form.handle_event(&key_event(KeyCode::Enter));
        assert!(!form.popup_filtered_tasks.iter().any(|t| t.id == Some(b_id)));
        // Task A itself is also excluded from available_tasks during init, so the popup is empty.
        assert!(form.popup_filtered_tasks.is_empty());
    }

    #[test]
    fn dependency_picker_keeps_selected_task_visible() {
        let repo = Arc::new(StubRepository::default());
        let project_id = repo.create_project("Alpha", "", None).unwrap().id.unwrap();
        let version_id = repo.default_version_id(project_id).unwrap();
        for i in 0..30 {
            repo.create_task(
                project_id,
                version_id,
                &format!("Dep{i:02}"),
                "",
                Status::Todo,
                Priority::Low,
            )
            .unwrap();
        }
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(version_id);
        form.init().unwrap();
        form.active_field = 4;
        form.handle_event(&key_event(KeyCode::Enter));
        assert!(form.show_dep_popup());

        let before = render_to_string(&form, 100, 40);
        assert!(before.contains("Dep00"));

        for _ in 0..25 {
            form.handle_event(&key_event(KeyCode::Down));
        }
        let after = render_to_string(&form, 100, 40);
        assert_eq!(form.popup_selected, 25);
        assert!(after.contains("Dep25"), "selection not visible:\n{after}");
        assert!(
            !after.contains("Dep00"),
            "first row should have scrolled out:\n{after}"
        );
    }

    #[test]
    fn page_keys_scroll_notes_only_when_notes_section_is_focused() {
        let repo = Arc::new(StubRepository::default());
        let project_id = repo.create_project("Alpha", "", None).unwrap().id.unwrap();
        let version_id = repo.default_version_id(project_id).unwrap();
        let task_id = repo
            .create_task(
                project_id,
                version_id,
                "Task",
                "",
                Status::Todo,
                Priority::Low,
            )
            .unwrap()
            .id
            .unwrap();
        for i in 0..40 {
            repo.add_task_note(task_id, &format!("note-{i:02}"))
                .unwrap();
        }
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(version_id);
        form.set_task_id(Some(task_id));
        form.init().unwrap();

        // Not focused: PageDown does nothing to the notes.
        form.active_field = 0;
        form.handle_event(&key_event(KeyCode::PageDown));
        assert_eq!(form.notes_scroll.offset(), 0);

        form.active_field = 5;
        let top = render_to_string(&form, 80, 30);
        assert!(top.contains("note-39"));
        form.handle_event(&key_event(KeyCode::PageDown));
        let scrolled = render_to_string(&form, 80, 30);
        assert!(
            !scrolled.contains("note-00"),
            "notes did not scroll:\n{scrolled}"
        );

        // Paging back up returns to the first note.
        form.handle_event(&key_event(KeyCode::PageUp));
        form.handle_event(&key_event(KeyCode::PageUp));
        let back = render_to_string(&form, 80, 30);
        assert!(back.contains("note-39"));
    }

    #[test]
    fn page_keys_scroll_dependencies_when_section_is_focused() {
        let repo = Arc::new(StubRepository::default());
        let project_id = repo.create_project("Alpha", "", None).unwrap().id.unwrap();
        let version_id = repo.default_version_id(project_id).unwrap();
        let task_id = repo
            .create_task(
                project_id,
                version_id,
                "Task",
                "",
                Status::Todo,
                Priority::Low,
            )
            .unwrap()
            .id
            .unwrap();
        for i in 0..20 {
            let dep = repo
                .create_task(
                    project_id,
                    version_id,
                    &format!("Dep{i:02}"),
                    "",
                    Status::Todo,
                    Priority::Low,
                )
                .unwrap();
            repo.add_dependency(task_id, dep.id.unwrap()).unwrap();
        }
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(version_id);
        form.set_task_id(Some(task_id));
        form.init().unwrap();

        form.active_field = 4;
        form.handle_event(&key_event(KeyCode::PageDown));
        assert!(form.deps_scroll.offset() > 0);
        // Pressing past the end is clamped on render, not accumulated.
        for _ in 0..10 {
            form.handle_event(&key_event(KeyCode::PageDown));
        }
        render_to_string(&form, 80, 30);
        let max = form.deps_scroll.offset();
        form.handle_event(&key_event(KeyCode::PageUp));
        assert!(form.deps_scroll.offset() < max);
    }

    #[test]
    fn long_description_wraps_within_block() {
        let (repo, _form, project_id) = setup();
        repo.create_task(
            project_id,
            repo.default_version_id(project_id).unwrap(),
            "Auth",
            "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap();
        let task = repo.list_tasks_by_project(project_id).unwrap().remove(0);
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(repo.default_version_id(project_id).unwrap());
        form.set_task_id(task.id);
        form.init().unwrap();
        let backend = TestBackend::new(40, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| form.render(frame, frame.area(), &UiContext::default()))
            .unwrap();
        let text = buffer_to_string(terminal.backend().buffer());
        let lines: Vec<&str> = text.split('\n').collect();
        let title_row = lines
            .iter()
            .position(|l| l.contains("Description"))
            .expect("Description block rendered");
        // Second text row of the Description block (title row + 2).
        let row = lines[title_row + 2];
        let inner = row.trim_matches(|c: char| c == '│' || c == ' ');
        assert!(
            !inner.is_empty(),
            "Description row 2 should hold wrapped text, got {row:?}"
        );
        assert!(
            text.contains("alpha"),
            "first word of long description must be visible:\n{text}"
        );
    }

    #[test]
    fn task_form_long_description_snapshot() {
        let (repo, _form, project_id) = setup();
        let task = repo
            .create_task(
                project_id,
                repo.default_version_id(project_id).unwrap(),
                "Auth",
                "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap();
        let mut form = TaskForm::new(repo.clone());
        form.set_version_id(repo.default_version_id(project_id).unwrap());
        form.set_task_id(task.id);
        form.init().unwrap();
        insta::assert_snapshot!(render_to_string(&form, 40, 28));
    }
}
