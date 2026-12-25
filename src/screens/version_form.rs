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
use crate::domain::version::VersionStatus;
use crate::screens::components::fields::{
    field_cursor_x, render_description_field, render_field, render_readonly_field,
};
use crate::screens::components::form::{
    TextTarget, handle_text_keys, is_submit, next_field, render_form_frame,
};
use crate::screens::components::keys::{ctrl, key, key_press};
use crate::screens::{Action, Component, Screen, UiContext};

/// Fields in tab and visual order.
const NAME: u8 = 0;
const STATUS: u8 = 1;
const DESCRIPTION: u8 = 2;

pub struct VersionForm {
    repo: Arc<dyn Repository>,
    project_id: i64,
    version_id: Option<i64>,
    name: String,
    description: TextArea<'static>,
    status: VersionStatus,
    active_field: u8,
    return_to: Screen,
}

impl VersionForm {
    pub const KEYBINDINGS: &[(KeyEvent, &'static str)] = &[
        (ctrl('s'), "Submit"),
        (ctrl('a'), "Assist"),
        (key(KeyCode::Tab), "Next field"),
        (key(KeyCode::Esc), "Cancel"),
    ];

    pub fn new(repo: Arc<dyn Repository>) -> Self {
        Self {
            repo,
            project_id: 0,
            version_id: None,
            name: String::new(),
            description: TextArea::default(),
            status: VersionStatus::Backlog,
            active_field: NAME,
            return_to: Screen::ProjectList,
        }
    }

    pub fn set_project_id(&mut self, project_id: i64) {
        self.project_id = project_id;
    }

    pub fn set_version_id(&mut self, version_id: Option<i64>) {
        self.version_id = version_id;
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
            kind: Some(FormKind::Version),
            project_id: Some(self.project_id),
            version_id: self.version_id,
            name: self.name.clone(),
            description: self.description.lines().join("\n"),
            status: Some(self.status.as_str().to_string()),
            ..FormDraft::default()
        }
    }

    /// Copies the accepted fields into the form. The user still reviews them
    /// and saves with the normal shortcut.
    pub fn apply_proposal(&mut self, proposal: &Proposal) -> bool {
        let Proposal::Version {
            name,
            description,
            status,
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
        if let Some(status) = status
            && let Ok(status) = VersionStatus::try_from(status.as_str())
        {
            self.status = status;
        }
        true
    }
}

impl VersionForm {
    /// Routes an editing key to the active text field. The status field takes
    /// no text, so keys there are ignored.
    fn handle_field_key(&mut self, code: KeyCode) {
        let target = match self.active_field {
            NAME => TextTarget::Line(&mut self.name),
            DESCRIPTION => TextTarget::Area(&mut self.description),
            _ => return,
        };
        handle_text_keys(target, code);
    }
}

impl Component for VersionForm {
    fn init(&mut self) -> anyhow::Result<()> {
        if let Some(id) = self.version_id {
            let version = application::versions::get(self.repo.as_ref(), id)?;
            self.project_id = version.project_id;
            self.name = version.name;
            let mut textarea = TextArea::default();
            textarea.insert_str(&version.description);
            textarea.move_cursor(CursorMove::Jump(0, 0));
            self.description = textarea;
            self.status = version.status;
        } else {
            self.name = application::versions::next_name(self.repo.as_ref(), self.project_id)?;
            self.description = TextArea::default();
            self.status = VersionStatus::Backlog;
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
            return Some(Action::SaveVersion {
                version_id: self.version_id,
                project_id: self.project_id,
                name: self.name.clone(),
                description: self.description.lines().join("\n"),
                status: self.status,
            });
        }
        match code {
            KeyCode::Esc => Some(Action::Navigate(self.return_to.clone())),
            KeyCode::Tab => {
                self.active_field = next_field(self.active_field, 3);
                None
            }
            KeyCode::Left if self.active_field == STATUS => {
                self.status = self.status.prev();
                None
            }
            KeyCode::Right | KeyCode::Char(' ') if self.active_field == STATUS => {
                self.status = self.status.next();
                None
            }
            _ => {
                self.handle_field_key(code);
                None
            }
        }
    }

    fn render(&self, frame: &mut Frame, area: Rect, ui: &UiContext) {
        let title = if self.version_id.is_some() {
            "Edit Version"
        } else {
            "Create Version"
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

        render_readonly_field(
            frame,
            chunks[1],
            "Status",
            self.status.label(),
            self.active_field == STATUS,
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

        if self.active_field == NAME {
            let x = field_cursor_x(chunks[0], &self.name);
            let y = chunks[0].y + 1;
            frame.set_cursor_position((x, y));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crossterm::event::KeyCode;

    use crate::db::repository::{ProjectRepository, VersionRepository};
    use crate::db::stub::StubRepository;
    use crate::screens::test_utils::{
        buffer_to_string, char_event, ctrl_s_event, key_event, render_to_string,
    };
    use crate::screens::{Action, Component, Screen};

    use super::*;

    fn repo_with_project() -> (Arc<StubRepository>, i64) {
        let repo = Arc::new(StubRepository::default());
        let project_id = repo.create_project("Alpha", "", None).unwrap().id.unwrap();
        (repo, project_id)
    }

    fn form_for_create() -> VersionForm {
        let (repo, project_id) = repo_with_project();
        let mut form = VersionForm::new(repo);
        form.set_project_id(project_id);
        form.init().unwrap();
        form
    }

    fn form_for_edit() -> (VersionForm, Arc<StubRepository>) {
        let (repo, project_id) = repo_with_project();
        let version = repo
            .create_version(project_id, "v1.0.0", "Description")
            .unwrap();
        let mut form = VersionForm::new(repo.clone());
        form.set_project_id(project_id);
        form.set_version_id(version.id);
        form.init().unwrap();
        (form, repo)
    }

    #[test]
    fn init_suggests_next_name_when_create() {
        let (repo, project_id) = repo_with_project();
        repo.create_version(project_id, "v0.1.0", "").unwrap();
        let mut form = VersionForm::new(repo);
        form.set_project_id(project_id);
        form.init().unwrap();
        assert_eq!(form.name, "v0.2.0");
        assert_eq!(form.status, VersionStatus::Backlog);
        assert_eq!(form.active_field, NAME);
    }

    #[test]
    fn init_loads_on_edit() {
        let (form, _repo) = form_for_edit();
        assert_eq!(form.name, "v1.0.0");
        assert_eq!(form.description.lines().join("\n"), "Description");
        assert_eq!(form.status, VersionStatus::Backlog);
        assert!(form.version_id.is_some());
    }

    #[test]
    fn init_clears_state_on_create_after_edit() {
        let (repo, project_id) = repo_with_project();
        let mut form = VersionForm::new(repo);
        form.set_project_id(project_id);
        form.init().unwrap();
        form.handle_event(&char_event('X'));
        form.init().unwrap();
        assert_eq!(form.name, "v0.1.0");
    }

    #[test]
    fn tab_rotates_through_all_three_fields() {
        let mut form = form_for_create();
        form.handle_event(&key_event(KeyCode::Tab));
        assert_eq!(form.active_field, STATUS);
        form.handle_event(&key_event(KeyCode::Tab));
        assert_eq!(form.active_field, DESCRIPTION);
        form.handle_event(&key_event(KeyCode::Tab));
        assert_eq!(form.active_field, NAME);
    }

    #[test]
    fn arrows_cycle_status_when_status_field_active() {
        let mut form = form_for_create();
        form.active_field = STATUS;
        form.handle_event(&key_event(KeyCode::Right));
        assert_eq!(form.status, VersionStatus::Open);
        form.handle_event(&key_event(KeyCode::Right));
        assert_eq!(form.status, VersionStatus::Released);
        form.handle_event(&key_event(KeyCode::Right));
        assert_eq!(form.status, VersionStatus::Backlog);
        // The left arrow walks the cycle backwards.
        form.handle_event(&key_event(KeyCode::Left));
        assert_eq!(form.status, VersionStatus::Released);
        form.handle_event(&key_event(KeyCode::Left));
        assert_eq!(form.status, VersionStatus::Open);
        form.handle_event(&key_event(KeyCode::Left));
        assert_eq!(form.status, VersionStatus::Backlog);
    }

    #[test]
    fn space_advances_status_when_status_field_active() {
        let mut form = form_for_create();
        form.active_field = STATUS;
        form.handle_event(&char_event(' '));
        assert_eq!(form.status, VersionStatus::Open);
    }

    #[test]
    fn arrows_and_space_only_change_status_when_status_is_active() {
        let mut form = form_for_create();
        assert_eq!(form.active_field, NAME);
        form.handle_event(&key_event(KeyCode::Right));
        form.handle_event(&key_event(KeyCode::Left));
        form.handle_event(&char_event(' '));
        assert_eq!(form.status, VersionStatus::Backlog);

        form.active_field = DESCRIPTION;
        form.handle_event(&key_event(KeyCode::Right));
        form.handle_event(&key_event(KeyCode::Left));
        form.handle_event(&char_event(' '));
        assert_eq!(form.status, VersionStatus::Backlog);
    }

    #[test]
    fn typing_is_ignored_on_status_field() {
        let mut form = form_for_create();
        form.active_field = STATUS;
        let before = form.name.clone();
        form.handle_event(&char_event('z'));
        assert_eq!(form.name, before);
    }

    #[test]
    fn long_description_word_wraps_instead_of_clipping() {
        let mut form = form_for_create();
        form.description.insert_str(
            "Esta descripción de versión es bastante más larga que el ancho disponible para que haga wrap",
        );
        let text = render_to_string(&form, 60, 24);
        assert!(text.contains("wrap"), "description was clipped:\n{text}");
    }

    #[test]
    fn long_description_keeps_cursor_line_visible() {
        let mut form = form_for_create();
        form.active_field = DESCRIPTION;
        for i in 0..20 {
            for c in format!("line{i:02}").chars() {
                form.handle_event(&key_event(KeyCode::Char(c)));
            }
            if i < 19 {
                form.handle_event(&key_event(KeyCode::Enter));
            }
        }
        let text = render_to_string(&form, 60, 24);
        assert!(text.contains("line19"), "cursor line not visible:\n{text}");
        assert!(!text.contains("line00"), "textarea did not scroll:\n{text}");
    }

    #[test]
    fn submit_emits_save_version_for_create() {
        let mut form = form_for_create();
        let project_id = form.project_id;
        let action = form.handle_event(&ctrl_s_event());
        assert_eq!(
            action,
            Some(Action::SaveVersion {
                version_id: None,
                project_id,
                name: "v0.1.0".to_string(),
                description: String::new(),
                status: VersionStatus::Backlog,
            })
        );
    }

    #[test]
    fn submit_emits_save_version_with_status_on_edit() {
        let (mut form, _repo) = form_for_edit();
        form.active_field = STATUS;
        form.handle_event(&key_event(KeyCode::Right));
        form.handle_event(&key_event(KeyCode::Right));
        let action = form.handle_event(&ctrl_s_event());
        let Some(Action::SaveVersion {
            version_id, status, ..
        }) = action
        else {
            panic!("expected SaveVersion");
        };
        assert!(version_id.is_some());
        assert_eq!(status, VersionStatus::Released);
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
    fn renders_fields_and_title() {
        let form = form_for_create();
        let text = render_to_string(&form, 60, 20);
        assert!(text.contains("Create Version"));
        assert!(text.contains("Name"));
        assert!(text.contains("Description"));
        assert!(text.contains("Status"));
        assert!(text.contains("v0.1.0"));
    }

    #[test]
    fn edit_mode_renders_edit_title() {
        let (form, _repo) = form_for_edit();
        let backend = ratatui::backend::TestBackend::new(60, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| form.render(frame, frame.area(), &UiContext::default()))
            .unwrap();
        let text = buffer_to_string(terminal.backend().buffer());
        assert!(text.contains("Edit Version"));
        assert!(text.contains("v1.0.0"));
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
        let status_row = short_lines
            .iter()
            .position(|line| line.contains("Status"))
            .expect("Status rendered");
        let description_row = short_lines
            .iter()
            .position(|line| line.contains("Description"))
            .expect("Description rendered");
        assert!(name_row < status_row, "{short}");
        assert!(status_row < description_row, "{short}");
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
    fn version_form_default_snapshot() {
        let form = form_for_create();
        insta::assert_snapshot!(render_to_string(&form, 60, 20));
    }

    #[test]
    fn version_form_with_text_snapshot() {
        let mut form = form_for_create();
        form.handle_event(&char_event('!'));
        form.handle_event(&key_event(KeyCode::Tab));
        form.handle_event(&key_event(KeyCode::Right));
        form.handle_event(&key_event(KeyCode::Tab));
        for c in "First cut".chars() {
            form.handle_event(&char_event(c));
        }
        insta::assert_snapshot!(render_to_string(&form, 60, 20));
    }

    #[test]
    fn applying_a_proposal_updates_the_status_and_keeps_the_rest() {
        let mut form = form_for_create();
        let proposal = crate::application::assistant::Proposal::Version {
            summary: None,
            name: Some("1.2.0".to_string()),
            description: Some("Second cut".to_string()),
            status: Some("open".to_string()),
        };
        assert!(form.apply_proposal(&proposal));
        assert_eq!(form.name, "1.2.0");
        assert_eq!(form.status, VersionStatus::Open);
        assert_eq!(form.description.lines().join("\n"), "Second cut");
    }

    #[test]
    fn keybindings_match_spec() {
        let keys: Vec<(KeyCode, &str)> = VersionForm::KEYBINDINGS
            .iter()
            .map(|(event, label)| (event.code, *label))
            .collect();
        assert_eq!(
            keys,
            vec![
                (KeyCode::Char('s'), "Submit"),
                (KeyCode::Char('a'), "Assist"),
                (KeyCode::Tab, "Next field"),
                (KeyCode::Esc, "Cancel"),
            ]
        );
    }
}
