// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! External editor integration: resolve the directory behind `E` and hand the
//! request to the TUI loop, which suspends the terminal around the process.

use std::path::PathBuf;

use crate::config::EditorConfig;
use crate::db::repository::Repository;
use crate::domain::agent_run::AgentRun;
use crate::editor;

use super::App;

impl App {
    /// Installs the editor resolved from `config.toml` and the environment.
    pub fn set_editor_config(&mut self, editor: EditorConfig) {
        self.editor = editor;
    }

    /// The resolved editor configuration.
    pub fn editor_config(&self) -> &EditorConfig {
        &self.editor
    }

    /// The directory the TUI loop must open in the editor, if one is waiting.
    pub fn take_editor_request(&mut self) -> Option<PathBuf> {
        self.pending_editor.take()
    }

    /// Reports a failure from suspending, launching or resuming the editor.
    pub(crate) fn editor_failed(&mut self, message: impl Into<String>) {
        self.push_error(message.into());
    }

    fn request_editor(&mut self, directory: PathBuf) {
        match editor::validate(&self.editor, &directory) {
            Ok(()) => self.pending_editor = Some(directory),
            Err(error) => self.push_error(error.to_string()),
        }
    }

    /// Opens the project's working directory, with an actionable error when it
    /// has none or the path is invalid.
    pub(crate) fn open_project_working_dir(&mut self, project_id: i64) {
        match project_working_dir(self.repo.as_ref(), project_id) {
            Ok(directory) => self.request_editor(directory),
            Err(message) => self.push_error(message),
        }
    }

    /// Opens the latest run's worktree when it is active or retained, else the
    /// project working directory.
    pub(crate) fn open_task_worktree_or_project(&mut self, task_id: i64) {
        let task = match self.repo.get_task(task_id) {
            Ok(task) => task,
            Err(error) => {
                self.push_error(error.user_message());
                return;
            }
        };
        let runs = match self.repo.list_agent_runs(task_id) {
            Ok(runs) => runs,
            Err(error) => {
                self.push_error(error.user_message());
                return;
            }
        };
        if let Some(path) = runs
            .first()
            .and_then(worktree_path)
            .filter(|path| !path.as_os_str().is_empty())
        {
            self.request_editor(path);
            return;
        }
        match project_working_dir(self.repo.as_ref(), task.project_id) {
            Ok(directory) => self.request_editor(directory),
            Err(message) => self.push_error(message),
        }
    }

    /// Opens the worktree of the run visible in the agent panel: the selected
    /// run while the history overlay is open, the live session while it is
    /// shown, or the selected saved run. It never falls back to another
    /// directory without telling the user.
    pub(crate) fn open_agent_worktree(&mut self) {
        let Some(panel) = self.agent_panel.as_ref() else {
            return;
        };
        let target = if panel.history_open || !panel.show_live {
            match panel.history.get(panel.selected_run) {
                Some(run) => worktree_or_error(run),
                None => Err("no run is selected in the history".to_string()),
            }
        } else {
            match self
                .active_run
                .as_ref()
                .filter(|run| run.task_id == panel.task_id)
            {
                Some(active) => {
                    let record = active
                        .run_id
                        .and_then(|run_id| {
                            panel
                                .history
                                .iter()
                                .find(|record| record.id == Some(run_id))
                        })
                        .or_else(|| {
                            active.session.as_ref().and_then(|session| {
                                panel
                                    .history
                                    .iter()
                                    .find(|record| record.session_id == session.as_str())
                            })
                        });
                    match record {
                        Some(run) => worktree_or_error(run),
                        None => Err(format!(
                            "the live session for task #{} has no worktree yet",
                            panel.task_id
                        )),
                    }
                }
                None => Err(format!(
                    "there is no live worktree for task #{}",
                    panel.task_id
                )),
            }
        };
        match target {
            Ok(directory) => self.request_editor(directory),
            Err(message) => self.push_error(message),
        }
    }
}

fn project_working_dir(repo: &dyn Repository, project_id: i64) -> Result<PathBuf, String> {
    let project = repo
        .get_project(project_id)
        .map_err(|error| error.user_message())?;
    match project
        .working_dir
        .as_deref()
        .map(str::trim)
        .filter(|directory| !directory.is_empty())
    {
        Some(directory) => Ok(PathBuf::from(directory)),
        None => Err(format!(
            "project '{}' has no working directory; edit the project (e) to set one",
            project.name
        )),
    }
}

fn worktree_path(run: &AgentRun) -> Option<PathBuf> {
    let workspace = run.workspace.as_ref()?;
    if !workspace.state.has_worktree() || workspace.path.trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(&workspace.path))
}

fn worktree_or_error(run: &AgentRun) -> Result<PathBuf, String> {
    if let Some(path) = worktree_path(run) {
        return Ok(path);
    }
    let label = run
        .id
        .map(|id| format!("run #{id}"))
        .unwrap_or_else(|| "the selected run".to_string());
    match run.workspace.as_ref() {
        Some(workspace) if !workspace.state.has_worktree() => Err(format!(
            "{label} has no active or retained worktree (state: {})",
            workspace.state.as_str()
        )),
        Some(_) => Err(format!("{label} has no usable worktree path")),
        None => Err(format!("{label} has no isolated worktree")),
    }
}
