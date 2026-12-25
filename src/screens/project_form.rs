// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
};
use ratatui_textarea::{CursorMove, TextArea};

use crate::application;
use crate::application::assistant::{FormDraft, FormKind, Proposal};
use crate::db::repository::Repository;
use crate::screens::components::fields::{field_cursor_x, render_description_field, render_field};
use crate::screens::components::form::{
    TextTarget, handle_text_keys, is_submit, next_field, render_form_frame,
};
use crate::screens::components::keys::{ctrl, key, key_press};
use crate::screens::{Action, Component, Screen, UiContext};

/// Fields in tab and visual order.
const NAME: u8 = 0;
const WORKING_DIR: u8 = 1;
const DESCRIPTION: u8 = 2;

pub struct ProjectForm {
    repo: Arc<dyn Repository>,
    project_id: Option<i64>,
    name: String,
    description: TextArea<'static>,
    working_dir: String,
    /// Directory proposed when creating a project. Injected by the
    /// composition root; the form never reads the environment itself. `None`
    /// leaves the field empty.
    default_working_dir: Option<String>,
    active_field: u8,
    return_to: Screen,
}

impl ProjectForm {
    pub const KEYBINDINGS: &[(KeyEvent, &'static str)] = &[
        (ctrl('s'), "Submit"),
        (ctrl('a'), "Assist"),
        (key(KeyCode::Esc), "Cancel"),
    ];

    pub fn new(repo: Arc<dyn Repository>) -> Self {
        Self {
            repo,
            project_id: None,
            name: String::new(),
            description: TextArea::default(),
            working_dir: String::new(),
            default_working_dir: None,
            active_field: NAME,
            return_to: Screen::ProjectList,
        }
    }

    pub fn set_project_id(&mut self, project_id: Option<i64>) {
        self.project_id = project_id;
    }

    /// Sets the directory proposed when creating a project, typically the
    /// directory `pmp` was started from. Editing always keeps the project's
    /// own value.
    pub fn set_default_working_dir(&mut self, dir: Option<String>) {
        self.default_working_dir = dir;
    }

    pub fn set_return_to(&mut self, screen: &Screen) {
        self.return_to = screen.clone();
    }

    pub fn return_to(&self) -> &Screen {
        &self.return_to
    }

    /// The values the user already typed, for the assistant prompt.
    pub fn draft(&self) -> FormDraft {
        FormDraft {
            kind: Some(FormKind::Project),
            project_id: self.project_id,
            name: self.name.clone(),
            description: self.description.lines().join("\n"),
            working_dir: self.working_dir.clone(),
            ..FormDraft::default()
        }
    }

    /// Copies the accepted fields into the form. The user still reviews them
    /// and saves with the normal shortcut.
    pub fn apply_proposal(&mut self, proposal: &Proposal) -> bool {
        let Proposal::Project {
            name,
            description,
            working_dir,
            ..
        } = proposal
        else {
            return false;
        };
        if let Some(name) = name {
            self.name.clone_from(name);
        }
        if let Some(description) = description {
            let mut textarea = TextArea::default();
            textarea.insert_str(description);
            textarea.move_cursor(CursorMove::Jump(0, 0));
            self.description = textarea;
        }
        if let Some(working_dir) = working_dir {
            self.working_dir.clone_from(working_dir);
        }
        true
    }
}

impl ProjectForm {
    /// Routes an editing key to the active field (name, working directory or
    /// description).
    fn handle_field_key(&mut self, code: KeyCode) {
        let target = match self.active_field {
            NAME => TextTarget::Line(&mut self.name),
            WORKING_DIR => TextTarget::Line(&mut self.working_dir),
            _ => TextTarget::Area(&mut self.description),
        };
        handle_text_keys(target, code);
    }
}

impl Component for ProjectForm {
    fn init(&mut self) -> anyhow::Result<()> {
        if let Some(id) = self.project_id {
            let project = application::projects::get(self.repo.as_ref(), id)?;
            self.name = project.name;
            let mut textarea = TextArea::default();
            textarea.insert_str(&project.description);
            textarea.move_cursor(CursorMove::Jump(0, 0));
            self.description = textarea;
            self.working_dir = project.working_dir.unwrap_or_default();
        } else {
            self.name.clear();
            self.description = TextArea::default();
            self.working_dir = self.default_working_dir.clone().unwrap_or_default();
        }
        self.active_field = NAME;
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
            return Some(Action::SaveProject {
                project_id: self.project_id,
                name: self.name.clone(),
                description: self.description.lines().join("\n"),
                working_dir: self.working_dir.clone(),
            });
        }
        match code {
            KeyCode::Esc => Some(Action::Navigate(self.return_to.clone())),
            KeyCode::Tab => {
                self.active_field = next_field(self.active_field, 3);
                None
            }
            _ => {
                self.handle_field_key(code);
                None
            }
        }
    }

    fn render(&self, frame: &mut Frame, area: Rect, ui: &UiContext) {
        let title = if self.project_id.is_some() {
            "Edit Project"
        } else {
            "Create Project"
        };
        let inner = render_form_frame(frame, area, title, ui);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Min(5),
            ])
            .split(inner);

        render_field(
            frame,
            chunks[0],
            "Name *",
            &self.name,
            self.active_field == NAME,
            None,
            ui,
        );

        render_field(
            frame,
            chunks[1],
            "Working dir",
            &self.working_dir,
            self.active_field == WORKING_DIR,
            None,
            ui,
        );

        render_description_field(
            frame,
            chunks[2],
            "Description",
            &self.description,
            self.active_field == DESCRIPTION,
            ui,
        );

        match self.active_field {
            NAME => {
                let x = field_cursor_x(chunks[0], &self.name);
                let y = chunks[0].y + 1;
                frame.set_cursor_position((x, y));
            }
            WORKING_DIR => {
                let x = field_cursor_x(chunks[1], &self.working_dir);
                let y = chunks[1].y + 1;
                frame.set_cursor_position((x, y));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::db::repository::*;
    use std::sync::Arc;

    use crossterm::event::KeyCode;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use crate::db::stub::StubRepository;
    use crate::screens::test_utils::{
        buffer_to_string, char_event, ctrl_s_event, key_event, render_to_string,
    };
    use crate::screens::{Component, Screen, UiContext};

    use super::*;

    fn form_for_create() -> ProjectForm {
        let repo = Arc::new(StubRepository::default());
        let mut form = ProjectForm::new(repo.clone());
        form.init().unwrap();
        form
    }

    fn form_for_edit() -> ProjectForm {
        let repo = Arc::new(StubRepository::default());
        let project = repo.create_project("Alpha", "Description", None).unwrap();
        let mut form = ProjectForm::new(repo.clone());
        form.set_project_id(project.id);
        form.init().unwrap();
        form
    }

    #[test]
    fn edit_keeps_leading_blank_line_in_description() {
        let repo = Arc::new(StubRepository::default());
        let project = repo.create_project("Alpha", "\nSecond line", None).unwrap();
        let mut form = ProjectForm::new(repo.clone());
        form.set_project_id(project.id);
        form.init().unwrap();
        assert_eq!(form.description.lines(), ["", "Second line"]);
    }

    #[test]
    fn init_clears_form_state_when_create() {
        let mut form = form_for_create();
        form.handle_event(&char_event('A'));
        form.init().unwrap();
        assert!(form.name.is_empty());
        assert_eq!(form.active_field, NAME);
    }

    #[test]
    fn init_loads_project_data_when_edit() {
        let mut form = form_for_edit();
        form.set_return_to(&Screen::ProjectList);
        assert_eq!(form.name, "Alpha");
        assert_eq!(form.description.lines().join("\n"), "Description");
    }

    #[test]
    fn init_loads_and_clears_the_working_dir() {
        let repo = Arc::new(StubRepository::default());
        let project = repo
            .create_project("Alpha", "Desc", Some("/srv/repos/alpha"))
            .unwrap();
        let mut form = ProjectForm::new(repo.clone());
        form.set_project_id(project.id);
        form.init().unwrap();
        assert_eq!(form.working_dir, "/srv/repos/alpha");

        form.set_project_id(None);
        form.init().unwrap();
        assert!(form.working_dir.is_empty());
    }

    #[test]
    fn init_prefills_the_injected_working_dir_when_create() {
        let repo = Arc::new(StubRepository::default());
        let mut form = ProjectForm::new(repo);
        form.set_default_working_dir(Some("/home/me/checkout".to_string()));
        form.init().unwrap();
        assert_eq!(form.working_dir, "/home/me/checkout");
    }

    #[test]
    fn edit_wins_over_the_injected_working_dir() {
        let repo = Arc::new(StubRepository::default());
        let project = repo
            .create_project("Alpha", "Desc", Some("/srv/repos/alpha"))
            .unwrap();
        let mut form = ProjectForm::new(repo.clone());
        form.set_default_working_dir(Some("/home/me/checkout".to_string()));
        form.set_project_id(project.id);
        form.init().unwrap();
        assert_eq!(form.working_dir, "/srv/repos/alpha");

        // A project without a directory stays empty instead of borrowing the
        // directory pmp was started from.
        let plain = repo.create_project("Beta", "Desc", None).unwrap();
        form.set_project_id(plain.id);
        form.init().unwrap();
        assert!(form.working_dir.is_empty());
    }

    #[test]
    fn the_prefilled_working_dir_reaches_save_project() {
        let repo = Arc::new(StubRepository::default());
        let mut form = ProjectForm::new(repo);
        form.set_default_working_dir(Some("/home/me/checkout".to_string()));
        form.init().unwrap();
        for c in "Alpha".chars() {
            form.handle_event(&char_event(c));
        }
        assert!(matches!(
            form.handle_event(&ctrl_s_event()),
            Some(Action::SaveProject { working_dir, .. })
                if working_dir == "/home/me/checkout"
        ));
    }

    #[test]
    fn typing_in_the_second_field_edits_the_working_dir() {
        let mut form = form_for_create();
        form.handle_event(&key_event(KeyCode::Tab));
        assert_eq!(form.active_field, WORKING_DIR);
        for c in "/tmp/repo".chars() {
            form.handle_event(&char_event(c));
        }
        assert_eq!(form.working_dir, "/tmp/repo");
        assert_eq!(form.name, "");

        let action = form.handle_event(&ctrl_s_event());
        assert!(matches!(
            action,
            Some(Action::SaveProject { working_dir, .. }) if working_dir == "/tmp/repo"
        ));
    }

    #[test]
    fn typing_in_the_third_field_edits_the_description() {
        let mut form = form_for_create();
        form.handle_event(&key_event(KeyCode::Tab));
        form.handle_event(&key_event(KeyCode::Tab));
        assert_eq!(form.active_field, DESCRIPTION);
        for c in "Long description".chars() {
            form.handle_event(&char_event(c));
        }
        assert_eq!(form.description.lines().join("\n"), "Long description");
        assert_eq!(form.working_dir, "");
    }

    #[test]
    fn renders_the_working_dir_field() {
        let form = form_for_create();
        let backend = TestBackend::new(60, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| form.render(frame, frame.area(), &UiContext::default()))
            .unwrap();
        let text = buffer_to_string(terminal.backend().buffer());
        assert!(text.contains("Working dir"), "{text}");
    }

    #[test]
    fn edit_places_cursor_at_start_of_description() {
        let form = form_for_edit();
        assert_eq!(form.description.cursor(), (0, 0));
    }

    #[test]
    fn submit_emits_save_project_action() {
        let mut form = form_for_create();
        form.handle_event(&char_event('A'));
        form.handle_event(&char_event('l'));
        form.handle_event(&char_event('p'));
        form.handle_event(&char_event('h'));
        form.handle_event(&char_event('a'));
        let action = form.handle_event(&ctrl_s_event());
        if let Some(Action::SaveProject {
            project_id,
            name,
            description,
            working_dir,
        }) = &action
        {
            assert!(project_id.is_none());
            assert_eq!(name, "Alpha");
            assert!(description.is_empty());
            assert!(working_dir.is_empty());
        } else {
            panic!("Expected SaveProject action");
        }
    }

    #[test]
    fn submit_with_project_id_emits_save_project_with_id() {
        let repo = Arc::new(StubRepository::default());
        let project = repo.create_project("Alpha", "Desc", None).unwrap();
        let mut form = ProjectForm::new(repo);
        form.set_project_id(project.id);
        form.init().unwrap();
        let action = form.handle_event(&ctrl_s_event());
        if let Some(Action::SaveProject {
            project_id, name, ..
        }) = &action
        {
            assert_eq!(*project_id, project.id);
            assert_eq!(name, "Alpha");
        } else {
            panic!("Expected SaveProject action");
        }
    }

    #[test]
    fn esc_returns_to_return_to_screen() {
        let mut form = form_for_create();
        form.set_return_to(&Screen::ProjectDashboard { project_id: 42 });
        let action = form.handle_event(&key_event(KeyCode::Esc));
        assert_eq!(
            action,
            Some(Action::Navigate(Screen::ProjectDashboard {
                project_id: 42
            }))
        );
    }

    #[test]
    fn tab_switches_active_field() {
        let mut form = form_for_create();
        assert_eq!(form.active_field, NAME);
        form.handle_event(&key_event(KeyCode::Tab));
        assert_eq!(form.active_field, WORKING_DIR);
        form.handle_event(&key_event(KeyCode::Tab));
        assert_eq!(form.active_field, DESCRIPTION);
        form.handle_event(&key_event(KeyCode::Tab));
        assert_eq!(form.active_field, NAME);
    }

    #[test]
    fn text_input_goes_to_active_field() {
        let mut form = form_for_create();
        form.handle_event(&char_event('A'));
        assert_eq!(form.name, "A");
        form.handle_event(&key_event(KeyCode::Tab));
        form.handle_event(&char_event('B'));
        assert_eq!(form.name, "A");
        assert_eq!(form.working_dir, "B");
        form.handle_event(&key_event(KeyCode::Tab));
        form.handle_event(&char_event('C'));
        assert_eq!(form.description.lines().join("\n"), "C");
    }

    #[test]
    fn renders_name_and_description_fields() {
        let form = form_for_create();
        let backend = TestBackend::new(60, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| form.render(frame, frame.area(), &UiContext::default()))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let text = buffer_to_string(&buffer);
        assert!(text.contains("Create Project"));
        assert!(text.contains("Name"));
        assert!(text.contains("Description"));
    }

    #[test]
    fn edit_mode_renders_edit_title() {
        let form = form_for_edit();
        let backend = TestBackend::new(60, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| form.render(frame, frame.area(), &UiContext::default()))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let text = buffer_to_string(&buffer);
        assert!(text.contains("Edit Project"));
        assert!(text.contains("Alpha"));
    }

    #[test]
    fn fields_render_in_visual_order_with_description_taking_remaining_height() {
        let form = form_for_create();
        let short = render_to_string(&form, 60, 20);
        let short_lines: Vec<&str> = short.lines().collect();
        let name_row = short_lines
            .iter()
            .position(|line| line.contains("Name *"))
            .expect("Name rendered");
        let working_row = short_lines
            .iter()
            .position(|line| line.contains("Working dir"))
            .expect("Working dir rendered");
        let description_row = short_lines
            .iter()
            .position(|line| line.contains("Description"))
            .expect("Description rendered");
        assert!(name_row < working_row, "{short}");
        assert!(working_row < description_row, "{short}");
        assert!(short_lines[short_lines.len() - 2].contains('└'), "{short}");

        let tall = render_to_string(&form, 60, 40);
        let tall_lines: Vec<&str> = tall.lines().collect();
        let tall_description_row = tall_lines
            .iter()
            .position(|line| line.contains("Description"))
            .expect("Description rendered");
        assert_eq!(description_row, tall_description_row);
        let short_description_height = short_lines.len() - 2 - description_row;
        let tall_description_height = tall_lines.len() - 2 - tall_description_row;
        assert_eq!(tall_description_height, short_description_height + 20);
    }

    #[test]
    fn project_form_default_snapshot() {
        let form = form_for_create();
        insta::assert_snapshot!(render_to_string(&form, 60, 20));
    }

    #[test]
    fn project_form_with_text_snapshot() {
        let mut form = form_for_create();
        form.handle_event(&char_event('M'));
        form.handle_event(&char_event('y'));
        form.handle_event(&char_event(' '));
        form.handle_event(&char_event('P'));
        form.handle_event(&char_event('r'));
        form.handle_event(&char_event('o'));
        form.handle_event(&char_event('j'));
        form.handle_event(&char_event('e'));
        form.handle_event(&char_event('c'));
        form.handle_event(&char_event('t'));
        form.handle_event(&key_event(KeyCode::Tab));
        for c in "/tmp/my-project".chars() {
            form.handle_event(&char_event(c));
        }
        form.handle_event(&key_event(KeyCode::Tab));
        form.handle_event(&char_event('A'));
        form.handle_event(&char_event(' '));
        form.handle_event(&char_event('d'));
        form.handle_event(&char_event('e'));
        form.handle_event(&char_event('s'));
        form.handle_event(&char_event('c'));
        form.handle_event(&char_event('r'));
        form.handle_event(&char_event('i'));
        form.handle_event(&char_event('p'));
        form.handle_event(&char_event('t'));
        form.handle_event(&char_event('i'));
        form.handle_event(&char_event('o'));
        form.handle_event(&char_event('n'));
        insta::assert_snapshot!(render_to_string(&form, 60, 20));
    }

    #[test]
    fn applying_a_proposal_keeps_fields_the_agent_omitted() {
        let repo = Arc::new(crate::db::stub::StubRepository::default());
        let mut form = ProjectForm::new(repo);
        form.init().unwrap();
        form.name = "Manual".to_string();
        form.working_dir = "/tmp/manual".to_string();
        let proposal = crate::application::assistant::Proposal::Project {
            summary: Some("better name".to_string()),
            name: Some("Better".to_string()),
            description: Some("New description".to_string()),
            working_dir: None,
        };
        assert!(form.apply_proposal(&proposal));
        assert_eq!(form.name, "Better");
        assert_eq!(form.working_dir, "/tmp/manual");
        assert_eq!(form.description.lines().join("\n"), "New description");
    }

    #[test]
    fn a_proposal_for_another_form_is_rejected() {
        let repo = Arc::new(crate::db::stub::StubRepository::default());
        let mut form = ProjectForm::new(repo);
        form.init().unwrap();
        let proposal = crate::application::assistant::Proposal::Version {
            summary: None,
            name: Some("1.0.0".to_string()),
            description: None,
            status: None,
        };
        assert!(!form.apply_proposal(&proposal));
    }

    #[test]
    fn keybindings_match_spec() {
        let keys: Vec<(KeyCode, &str)> = ProjectForm::KEYBINDINGS
            .iter()
            .map(|(event, label)| (event.code, *label))
            .collect();
        assert_eq!(
            keys,
            vec![
                (KeyCode::Char('s'), "Submit"),
                (KeyCode::Char('a'), "Assist"),
                (KeyCode::Esc, "Cancel")
            ]
        );
    }

    #[test]
    fn long_description_wraps_within_block() {
        let repo = Arc::new(StubRepository::default());
        let project = repo.create_project("Alpha", "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu", None).unwrap();
        let mut form = ProjectForm::new(repo.clone());
        form.set_project_id(project.id);
        form.init().unwrap();
        let backend = TestBackend::new(40, 20);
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
            text.contains("zulu"),
            "last word of long description must be visible:\n{text}"
        );
    }

    #[test]
    fn project_form_long_description_snapshot() {
        let repo = Arc::new(StubRepository::default());
        let project = repo.create_project("Alpha", "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima mike november oscar papa quebec romeo sierra tango uniform victor whiskey xray yankee zulu", None).unwrap();
        let mut form = ProjectForm::new(repo.clone());
        form.set_project_id(project.id);
        form.init().unwrap();
        insta::assert_snapshot!(render_to_string(&form, 40, 20));
    }
}
