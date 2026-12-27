// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests for opening project directories and run worktrees from the TUI.

use std::path::Path;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyModifiers};

use crate::config::EditorConfig;
use crate::db::repository::{ProjectRepository, RepositoryPolicy, RunRepository, TaskRepository};
use crate::db::stub::StubRepository;
use crate::domain::agent_run::{CleanupState, RunWorkspace};
use crate::domain::task::{Priority, Status};
use crate::screens::Action;

use super::super::App;
use crate::screens::components::agent::AgentRunState;

fn editor_that_succeeds() -> EditorConfig {
    EditorConfig {
        command: Some("true".to_string()),
        args: Vec::new(),
    }
}

fn project_with_dir(repo: &StubRepository, dir: &Path) -> (i64, i64) {
    let project = repo
        .create_project("Alpha", "", Some(dir.to_str().unwrap()))
        .unwrap();
    let project_id = project.id.unwrap();
    let version_id = repo.default_version_id(project_id).unwrap();
    (project_id, version_id)
}

fn task(repo: &StubRepository, project_id: i64, version_id: i64) -> i64 {
    repo.create_task(
        project_id,
        version_id,
        "Implement editor",
        "",
        Status::Todo,
        Priority::Medium,
    )
    .unwrap()
    .id
    .unwrap()
}

fn workspace(path: &Path, state: CleanupState) -> RunWorkspace {
    RunWorkspace {
        repository_path: path.display().to_string(),
        path: path.display().to_string(),
        branch: "pmp/task-1-run-1".to_string(),
        base_commit: "abc".to_string(),
        state,
    }
}

fn run_with_workspace(
    repo: &StubRepository,
    task_id: i64,
    path: Option<&Path>,
    state: CleanupState,
) -> i64 {
    let run = repo.begin_agent_run(task_id, "claude", "sess-1").unwrap();
    let run_id = run.id.unwrap();
    if let Some(path) = path {
        repo.attach_agent_run_workspace(run_id, &workspace(path, state))
            .unwrap();
        if state != CleanupState::Active {
            repo.set_agent_run_cleanup_state(run_id, state).unwrap();
        }
    }
    run_id
}

fn active_run(app: &mut App, task_id: i64, version_id: i64, run_id: i64) {
    use crate::app::agents::AgentRun;
    app.active_run = Some(AgentRun {
        task_id,
        task_name: "Implement editor".to_string(),
        version_id,
        agent: "claude".to_string(),
        prompt: "prompt".to_string(),
        session: Some(crate::acp::SessionId::new("sess-1")),
        run_id: Some(run_id),
        turn: 1,
        queued: 0,
        state: AgentRunState::Running,
        model: None,
        cancel_requested: false,
        last_turn_cancelled: false,
        idle_deadline: None,
        idle_keep_open: false,
        idle_paused_since: None,
        closing: false,
    });
}

#[test]
fn open_project_dir_queues_the_configured_working_directory() {
    let repo = Arc::new(StubRepository::default());
    let dir = tempfile::tempdir().unwrap();
    let (project_id, _) = project_with_dir(&repo, dir.path());
    let mut app = App::new(repo);
    app.set_editor_config(editor_that_succeeds());

    app.dispatch(Action::OpenProjectWorkingDir { project_id });

    assert_eq!(app.take_editor_request().as_deref(), Some(dir.path()));
    assert!(app.error().is_none(), "{:?}", app.error());
}

#[test]
fn open_project_dir_without_working_dir_reports_an_actionable_error() {
    let repo = Arc::new(StubRepository::default());
    let project = repo.create_project("No dir", "", None).unwrap();
    let mut app = App::new(repo);
    app.set_editor_config(editor_that_succeeds());

    app.dispatch(Action::OpenProjectWorkingDir {
        project_id: project.id.unwrap(),
    });

    assert!(app.take_editor_request().is_none());
    let error = app.error().unwrap();
    assert!(error.contains("no working directory"), "{error}");
    assert!(error.contains("edit the project"), "{error}");
}

#[test]
fn editor_errors_are_reported_before_suspending_the_terminal() {
    let repo = Arc::new(StubRepository::default());
    let dir = tempfile::tempdir().unwrap();
    let (project_id, _) = project_with_dir(&repo, dir.path());

    // No editor configured: explicit configuration error.
    let mut app = App::new(repo.clone());
    app.dispatch(Action::OpenProjectWorkingDir { project_id });
    assert!(app.take_editor_request().is_none());
    let error = app.error().unwrap();
    assert!(
        error.to_lowercase().contains("no editor configured"),
        "{error}"
    );
    assert!(error.contains("PMP_EDITOR"), "{error}");

    // Invalid path: missing or a file, never a pending request.
    let missing = dir.path().join("missing");
    let missing_project = repo
        .create_project("Missing", "", Some(missing.to_str().unwrap()))
        .unwrap()
        .id
        .unwrap();
    let mut app = App::new(repo.clone());
    app.set_editor_config(editor_that_succeeds());
    app.dispatch(Action::OpenProjectWorkingDir {
        project_id: missing_project,
    });
    assert!(app.take_editor_request().is_none());
    assert!(
        app.error().unwrap().contains("does not exist"),
        "{:?}",
        app.error()
    );

    let file = dir.path().join("file.txt");
    std::fs::write(&file, "x").unwrap();
    let file_project = repo
        .create_project("File", "", Some(file.to_str().unwrap()))
        .unwrap()
        .id
        .unwrap();
    app.dispatch(Action::OpenProjectWorkingDir {
        project_id: file_project,
    });
    assert!(app.take_editor_request().is_none());
    assert!(
        app.error().unwrap().contains("not a directory"),
        "{:?}",
        app.error()
    );
    let _ = project_id;
}

#[test]
fn task_directory_prefers_the_latest_retained_worktree_and_falls_back_to_project() {
    let repo = Arc::new(StubRepository::default());
    let project_dir = tempfile::tempdir().unwrap();
    let worktree_dir = tempfile::tempdir().unwrap();
    let (project_id, version_id) = project_with_dir(&repo, project_dir.path());
    let task_id = task(&repo, project_id, version_id);
    let mut app = App::new(repo.clone());
    app.set_editor_config(editor_that_succeeds());

    // No runs yet: fallback to the project working directory.
    app.dispatch(Action::OpenTaskWorktreeOrProject { task_id });
    assert_eq!(
        app.take_editor_request().as_deref(),
        Some(project_dir.path())
    );

    // Latest run with a retained worktree wins.
    run_with_workspace(
        &repo,
        task_id,
        Some(worktree_dir.path()),
        CleanupState::Retained,
    );
    app.dispatch(Action::OpenTaskWorktreeOrProject { task_id });
    assert_eq!(
        app.take_editor_request().as_deref(),
        Some(worktree_dir.path())
    );

    // Once its worktree is removed, fall back to the project directory.
    let run_id = repo.list_agent_runs(task_id).unwrap()[0].id.unwrap();
    repo.set_agent_run_cleanup_state(run_id, CleanupState::Removed)
        .unwrap();
    app.dispatch(Action::OpenTaskWorktreeOrProject { task_id });
    assert_eq!(
        app.take_editor_request().as_deref(),
        Some(project_dir.path())
    );
}

#[test]
fn agent_panel_e_opens_the_live_worktree_and_never_falls_back() {
    let repo = Arc::new(StubRepository::default());
    let project_dir = tempfile::tempdir().unwrap();
    let worktree_dir = tempfile::tempdir().unwrap();
    let (project_id, version_id) = project_with_dir(&repo, project_dir.path());
    let task_id = task(&repo, project_id, version_id);
    let run_id = run_with_workspace(
        &repo,
        task_id,
        Some(worktree_dir.path()),
        CleanupState::Active,
    );
    let mut app = App::new(repo.clone());
    app.set_editor_config(editor_that_succeeds());
    active_run(&mut app, task_id, version_id, run_id);
    app.open_agent_panel(task_id);

    assert!(app.handle_agent_key(KeyCode::Char('E'), KeyModifiers::NONE));
    assert_eq!(
        app.take_editor_request().as_deref(),
        Some(worktree_dir.path())
    );
    assert!(app.error().is_none());

    // Remove the worktree state: E must explain the error and not fall back.
    repo.set_agent_run_cleanup_state(run_id, CleanupState::Removed)
        .unwrap();
    app.open_agent_panel(task_id);
    assert!(app.handle_agent_key(KeyCode::Char('E'), KeyModifiers::NONE));
    assert!(app.take_editor_request().is_none());
    let error = app.error().unwrap();
    assert!(error.contains("no active or retained worktree"), "{error}");
    assert!(!error.contains(project_dir.path().to_str().unwrap()));
}

#[test]
fn agent_history_e_opens_the_selected_run_worktree_or_reports_no_worktree() {
    let repo = Arc::new(StubRepository::default());
    let project_dir = tempfile::tempdir().unwrap();
    let worktree_dir = tempfile::tempdir().unwrap();
    let (project_id, version_id) = project_with_dir(&repo, project_dir.path());
    let task_id = task(&repo, project_id, version_id);
    // First run has a retained worktree; the newest one has none.
    let _first = run_with_workspace(
        &repo,
        task_id,
        Some(worktree_dir.path()),
        CleanupState::Retained,
    );
    let _newest = run_with_workspace(&repo, task_id, None, CleanupState::Active);
    let mut app = App::new(repo.clone());
    app.set_editor_config(editor_that_succeeds());
    app.open_agent_panel(task_id);

    // Open history and select the older run with a worktree.
    assert!(app.handle_agent_key(KeyCode::Char('h'), KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Down, KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Char('E'), KeyModifiers::NONE));
    assert_eq!(
        app.take_editor_request().as_deref(),
        Some(worktree_dir.path())
    );

    // Selecting the newest run without a worktree reports an error.
    assert!(app.handle_agent_key(KeyCode::Up, KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Char('E'), KeyModifiers::NONE));
    assert!(app.take_editor_request().is_none());
    let error = app.error().unwrap();
    assert!(error.contains("no isolated worktree"), "{error}");
}

#[test]
fn uppercase_e_during_follow_up_text_input_is_typed_not_dispatched() {
    let repo = Arc::new(StubRepository::default());
    let project_dir = tempfile::tempdir().unwrap();
    let worktree_dir = tempfile::tempdir().unwrap();
    let (project_id, version_id) = project_with_dir(&repo, project_dir.path());
    let task_id = task(&repo, project_id, version_id);
    let run_id = run_with_workspace(
        &repo,
        task_id,
        Some(worktree_dir.path()),
        CleanupState::Active,
    );
    let mut app = App::new(repo);
    app.set_editor_config(editor_that_succeeds());
    active_run(&mut app, task_id, version_id, run_id);
    app.open_agent_panel(task_id);
    assert!(app.handle_agent_key(KeyCode::Char('i'), KeyModifiers::NONE));

    assert!(app.handle_agent_key(KeyCode::Char('E'), KeyModifiers::NONE));
    assert!(app.take_editor_request().is_none());
    assert_eq!(app.agent_panel_view().unwrap().follow_up.unwrap().text, "E");
}
