// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The TUI keeps a small, observable record of what each agent session is
//! doing; C3 and C7 render it.

use std::collections::BTreeMap;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyModifiers};

use crate::acp::{
    AcpEvent, ContentBlock, Cost, ModelChoice, ModelPicker, PlanEntry, SessionId, SessionUpdate,
    SessionUpdateNotification, ToolCallStatus, ToolKind, Usage,
};
use crate::config::AgentProfile;
use crate::db::repository::{
    DependencyRepository, NoteRepository, ProjectRepository, RepositoryPolicy, RunRepository,
    TaskRepository,
};
use crate::db::stub::StubRepository;
use crate::domain::agent_run::AgentRunStatus;
use crate::domain::task::{Priority, Status};
use crate::screens::components::agent::AgentRunState;
use crate::screens::{Action, Screen};
use crate::tui::events::{AgentEvent, AgentFinished, AgentRunOutcome};

use super::*;

fn chunk(session: &str, text: &str) -> AgentEvent {
    AgentEvent {
        session: SessionId::new(session),
        agent: "claude".to_string(),
        event: AcpEvent::Update(SessionUpdateNotification {
            session_id: SessionId::new(session),
            update: SessionUpdate::AgentMessageChunk {
                content: ContentBlock::text(text),
                message_id: None,
            },
        }),
    }
}

fn usage_event(session: &str, used: u64, size: u64) -> AgentEvent {
    AgentEvent {
        session: SessionId::new(session),
        agent: "claude".to_string(),
        event: AcpEvent::Update(SessionUpdateNotification {
            session_id: SessionId::new(session),
            update: SessionUpdate::UsageUpdate {
                used,
                size,
                cost: None,
            },
        }),
    }
}

#[test]
fn agent_activity_starts_empty_and_records_the_profile() {
    let mut app = App::new(Arc::new(StubRepository::default()));
    assert!(app.agent_activity().is_empty());

    app.record_agent_event(chunk("sess-1", "step one"));
    let activity = app.agent_activity().get(&SessionId::new("sess-1")).unwrap();
    assert_eq!(activity.agent, "claude");
    assert!(activity.output.contains("step one"), "{}", activity.output);
    assert!(activity.usage.is_none());
    assert!(!activity.closed);
}

#[test]
fn agent_activity_merges_chunks_and_records_usage() {
    let mut app = App::new(Arc::new(StubRepository::default()));
    app.record_agent_event(chunk("sess-1", "step one"));
    app.record_agent_event(chunk("sess-1", "step two"));
    app.record_agent_event(AgentEvent {
        session: SessionId::new("sess-1"),
        agent: "claude".to_string(),
        event: AcpEvent::Update(SessionUpdateNotification {
            session_id: SessionId::new("sess-1"),
            update: SessionUpdate::UsageUpdate {
                used: 12_300,
                size: 200_000,
                cost: Some(Cost {
                    amount: 0.25,
                    currency: "USD".to_string(),
                }),
            },
        }),
    });

    let activity = app.agent_activity().get(&SessionId::new("sess-1")).unwrap();
    assert!(
        activity.output.contains("step onestep two"),
        "{}",
        activity.output
    );
    assert_eq!(
        activity.usage,
        Some(Usage {
            used: 12_300,
            size: 200_000,
            cost: Some(Cost {
                amount: 0.25,
                currency: "USD".to_string(),
            }),
        })
    );
}

#[test]
fn agent_activity_marks_a_closed_connection() {
    let mut app = App::new(Arc::new(StubRepository::default()));
    app.record_agent_event(AgentEvent {
        session: SessionId::new("sess-1"),
        agent: "gemini".to_string(),
        event: AcpEvent::Closed {
            reason: "the agent exited".to_string(),
        },
    });

    let activity = app.agent_activity().get(&SessionId::new("sess-1")).unwrap();
    assert_eq!(activity.agent, "gemini");
    assert!(activity.closed);
    assert!(activity.usage.is_none());
    assert!(activity.messages.is_empty());
}

#[test]
fn agent_activity_keeps_one_entry_per_session() {
    let mut app = App::new(Arc::new(StubRepository::default()));
    app.record_agent_event(chunk("sess-1", "one"));
    app.record_agent_event(chunk("sess-2", "two"));

    let activity = app.agent_activity();
    assert_eq!(activity.len(), 2);
    assert!(activity[&SessionId::new("sess-1")].output.contains("one"));
    assert!(activity[&SessionId::new("sess-2")].output.contains("two"));
}

#[test]
fn unserved_agent_requests_still_register_the_session() {
    let mut app = App::new(Arc::new(StubRepository::default()));
    app.record_agent_event(AgentEvent {
        session: SessionId::new("sess-1"),
        agent: "claude".to_string(),
        event: AcpEvent::Unserved {
            method: "session/request_permission".to_string(),
            id: "sim-ask".to_string(),
        },
    });

    let activity = app.agent_activity().get(&SessionId::new("sess-1")).unwrap();
    assert_eq!(activity.agent, "claude");
    assert!(activity.usage.is_none());
    assert!(activity.messages.is_empty());
}

fn profile(command: &str) -> AgentProfile {
    AgentProfile {
        command: command.to_string(),
        args: Vec::new(),
        env: BTreeMap::new(),
        model: None,
    }
}

/// A project with a temporary workspace and one task ready to implement.
fn ready_app(profiles: &[(&str, &str)]) -> (Arc<StubRepository>, App, i64, tempfile::TempDir) {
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
    app.set_agent_profiles(
        profiles
            .iter()
            .map(|(name, command)| (name.to_string(), profile(command)))
            .collect(),
    );
    (repo, app, task_id, workspace)
}

fn finished(task_id: i64, session: &SessionId, run_id: i64, text: &str) -> AgentFinished {
    AgentFinished {
        session: session.clone(),
        agent: "claude".to_string(),
        task_id,
        run_id,
        turn: 1,
        outcome: AgentRunOutcome::finished("end_turn"),
        transcript: text.to_string(),
        session_closed: false,
        queued: 0,
    }
}

fn turn(
    task_id: i64,
    session: &SessionId,
    run_id: i64,
    turn: u32,
    outcome: AgentRunOutcome,
    session_closed: bool,
) -> AgentFinished {
    AgentFinished {
        session: session.clone(),
        agent: "claude".to_string(),
        task_id,
        run_id,
        turn,
        outcome,
        transcript: String::new(),
        session_closed,
        queued: 0,
    }
}

#[test]
fn task_list_indicator_tracks_the_active_agent_run() {
    use crate::screens::UiContext;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn render_active_component(app: &mut App) -> String {
        let ui = UiContext::default();
        let backend = TestBackend::new(70, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        let component = app.active_component();
        terminal
            .draw(|frame| component.render(frame, frame.area(), &ui))
            .unwrap();
        crate::screens::test_utils::buffer_to_string(terminal.backend().buffer())
    }

    let (repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    let project_id = repo.list_projects().unwrap()[0].id.unwrap();
    let version_id = repo.default_version_id(project_id).unwrap();
    let second_id = repo
        .create_task(
            project_id,
            version_id,
            "Second task",
            "",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();
    app.dispatch(Action::Navigate(Screen::VersionDashboard {
        project_id,
        version_id,
    }));

    let before = render_active_component(&mut app);
    assert!(!before.contains("agent"), "{before}");

    app.dispatch(Action::ImplementTask { task_id });
    let started = render_active_component(&mut app);
    assert_eq!(started.matches("⠋ agent").count(), 1, "{started}");
    assert!(
        started
            .lines()
            .any(|line| line.contains("Implement C3") && line.contains("⠋ agent")),
        "{started}"
    );

    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    repo.update_task_status(task_id, Status::InProgress)
        .unwrap();
    app.finish_agent_turn(&turn(
        task_id,
        &session,
        7,
        1,
        AgentRunOutcome::finished("end_turn"),
        true,
    ));
    app.dispatch(Action::Refresh);
    let finished = render_active_component(&mut app);
    assert!(!finished.contains("agent"), "{finished}");
    assert!(finished.contains("In Review"), "{finished}");

    app.dispatch(Action::ImplementTask { task_id: second_id });
    let switched = render_active_component(&mut app);
    assert_eq!(switched.matches("⠋ agent").count(), 1, "{switched}");
    assert!(
        switched
            .lines()
            .any(|line| line.contains("Second task") && line.contains("⠋ agent")),
        "{switched}"
    );
    assert!(
        switched
            .lines()
            .any(|line| line.contains("Implement C3") && !line.contains("agent")),
        "{switched}"
    );
}

#[test]
fn request_task_run_validates_and_queues_the_only_profile() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);

    app.dispatch(Action::ImplementTask { task_id });

    let request = app.take_agent_request().expect("the run is queued");
    assert_eq!(request.agent, "claude");
    assert_eq!(request.prepared.task_id, task_id);
    assert!(request.prepared.prompt.contains("Implement C3"));
    assert_eq!(app.agent_run().unwrap().state, AgentRunState::Starting);
    assert_eq!(app.error(), None);
    assert!(
        app.take_agent_request().is_none(),
        "the request is consumed once"
    );
}

#[test]
fn launching_a_run_opens_the_panel_and_follows_live_output() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);

    app.dispatch(Action::ImplementTask { task_id });

    let view = app
        .agent_panel_view()
        .expect("the panel opens with the run");
    assert!(view.show_live);
    assert!(!view.history_open);
    assert_eq!(
        view.active.unwrap().output,
        "",
        "the session has not started yet"
    );

    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    app.record_agent_event(chunk(session.as_str(), "first line\n"));
    assert_eq!(
        app.agent_panel_view().unwrap().active.unwrap().output,
        "[agent] first line\n"
    );

    // Manual scrolling pauses the tail; new output does not drag it back.
    assert!(app.handle_agent_key(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.agent_panel_view().unwrap().scroll, 1);
    app.record_agent_event(chunk(session.as_str(), "second line\n"));
    assert_eq!(app.agent_panel_view().unwrap().scroll, 1);
    assert!(app.handle_agent_key(KeyCode::End, KeyModifiers::NONE));
    assert_eq!(app.agent_panel_view().unwrap().scroll, 0);

    // There are no tabs anymore; h opens the history overlay and Esc closes
    // only the overlay before a second Esc leaves the panel.
    assert!(app.handle_agent_key(KeyCode::Tab, KeyModifiers::NONE));
    assert!(app.agent_panel_view().unwrap().show_live);
    assert!(app.handle_agent_key(KeyCode::Char('1'), KeyModifiers::NONE));
    assert!(app.agent_panel_view().unwrap().show_live);
    assert!(app.handle_agent_key(KeyCode::Char('h'), KeyModifiers::NONE));
    assert!(app.agent_panel_view().unwrap().history_open);
    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.is_agent_panel_open());
    assert!(!app.agent_panel_view().unwrap().history_open);
    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.is_agent_panel_open());
    assert!(app.agent_run().is_some(), "Esc does not cancel the run");
}

#[test]
fn the_panel_loads_saved_transcripts_and_opens_the_selected_run() {
    use crate::screens::UiContext;
    use crate::screens::components::agent::render_panel;
    use crate::tui::transcript::{self, Writer};
    use ratatui::{Terminal, backend::TestBackend};

    fn rendered_panel(app: &App) -> String {
        let view = app.agent_panel_view().unwrap();
        let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
        let ui = UiContext::default();
        terminal
            .draw(|frame| render_panel(frame, frame.area(), &view, &ui))
            .unwrap();
        crate::screens::test_utils::buffer_to_string(terminal.backend().buffer())
    }

    fn answer(text: &str) -> SessionUpdate {
        SessionUpdate::AgentMessageChunk {
            content: ContentBlock::text(text),
            message_id: None,
        }
    }

    let (repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    let runs = tempfile::tempdir().unwrap();

    // Legacy transcript: bare session/update notifications.
    let first_path = runs.path().join("first.jsonl");
    let legacy = serde_json::json!({
        "sessionId": "sess-1",
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "First run output." }
        }
    });
    std::fs::write(&first_path, format!("{legacy}\n")).unwrap();
    let first = repo.begin_agent_run(task_id, "claude", "sess-1").unwrap();
    repo.set_agent_run_transcript(first.id.unwrap(), first_path.to_str().unwrap())
        .unwrap();
    repo.finish_agent_run(
        first.id.unwrap(),
        AgentRunStatus::Finished,
        Some("end_turn"),
        "first",
        "first note",
    )
    .unwrap();

    // Current transcript: version 2 envelopes, as the live run writes them.
    let second = repo.begin_agent_run(task_id, "codex", "sess-2").unwrap();
    let second_path = runs.path().join("second.jsonl");
    {
        let mut writer = Writer::open(&second_path, second.id.unwrap(), Vec::new()).unwrap();
        writer.append_update(
            1,
            &SessionUpdateNotification {
                session_id: SessionId::new("sess-2"),
                update: answer("Second run output."),
            },
        );
    }
    repo.set_agent_run_transcript(second.id.unwrap(), second_path.to_str().unwrap())
        .unwrap();
    repo.finish_agent_run(
        second.id.unwrap(),
        AgentRunStatus::Failed,
        None,
        "second",
        "second note",
    )
    .unwrap();

    app.open_agent_panel(task_id);
    let view = app.agent_panel_view().unwrap();
    assert!(!view.show_live);
    assert_eq!(view.history.len(), 2);
    let newest = view.transcript.expect("the newest saved transcript loads");
    let newest_messages = transcript::messages(newest);
    assert_eq!(newest_messages.len(), 1, "{newest_messages:?}");
    assert_eq!(newest_messages[0].text, "Second run output.");
    let rendered = rendered_panel(&app);
    assert!(rendered.contains("Second run output."), "{rendered}");
    assert!(!rendered.contains("no saved transcript"), "{rendered}");

    assert!(app.handle_agent_key(KeyCode::Char('h'), KeyModifiers::NONE));
    assert!(app.agent_panel_view().unwrap().history_open);
    assert!(app.handle_agent_key(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.agent_panel_view().unwrap().selected_run, 1);
    assert!(app.handle_agent_key(KeyCode::Enter, KeyModifiers::NONE));

    let view = app.agent_panel_view().unwrap();
    assert!(!view.history_open, "Enter closes the overlay");
    assert_eq!(view.selected_run, 1);
    let legacy_text = view
        .transcript
        .expect("the selected run loads its transcript");
    let legacy_messages = transcript::messages(legacy_text);
    assert_eq!(legacy_messages.len(), 1, "{legacy_messages:?}");
    assert_eq!(legacy_messages[0].text, "First run output.");
    let rendered = rendered_panel(&app);
    assert!(rendered.contains("First run output."), "{rendered}");
    assert!(!rendered.contains("no saved transcript"), "{rendered}");
}

#[test]
fn request_task_run_refuses_incomplete_dependencies() {
    let (repo, mut app, _task_id, _workspace) = ready_app(&[("claude", "unused")]);
    let project_id = repo.list_projects().unwrap()[0].id.unwrap();
    let version_id = repo.default_version_id(project_id).unwrap();
    let blocker = repo
        .create_task(
            project_id,
            version_id,
            "Blocker",
            "",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();
    let blocked = repo
        .create_task(
            project_id,
            version_id,
            "Blocked",
            "",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();
    repo.add_dependency(blocked, blocker).unwrap();

    app.dispatch(Action::ImplementTask { task_id: blocked });

    assert!(app.agent_run().is_none());
    assert!(app.take_agent_request().is_none());
    assert!(
        app.error().unwrap().contains("incomplete dependencies"),
        "{:?}",
        app.error()
    );
}

#[test]
fn request_task_run_without_profiles_explains_the_configuration() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[]);

    app.dispatch(Action::ImplementTask { task_id });

    assert!(app.agent_run().is_none());
    assert!(app.take_agent_request().is_none());
    assert!(
        app.error().unwrap().contains("agent profiles"),
        "{:?}",
        app.error()
    );
    assert!(
        app.error().unwrap().contains("pmp agents setup"),
        "the error should point at the assistant: {:?}",
        app.error()
    );
}

#[test]
fn multiple_profiles_open_the_picker_and_enter_queues_the_chosen_one() {
    let (_repo, mut app, task_id, _workspace) =
        ready_app(&[("claude", "claude-acp"), ("gemini", "gemini-acp")]);

    app.dispatch(Action::ImplementTask { task_id });
    assert!(app.agent_run().is_none());
    assert_eq!(app.agent_picker().unwrap().1, 0);

    assert!(app.handle_agent_key(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.agent_picker().unwrap().1, 1);
    assert!(app.handle_agent_key(KeyCode::Enter, KeyModifiers::NONE));

    assert!(app.agent_picker().is_none());
    assert_eq!(app.take_agent_request().unwrap().agent, "gemini");
    assert_eq!(app.agent_run().unwrap().state, AgentRunState::Starting);
}

#[test]
fn escape_closes_the_picker_without_queueing() {
    let (_repo, mut app, task_id, _workspace) =
        ready_app(&[("claude", "claude-acp"), ("gemini", "gemini-acp")]);
    app.dispatch(Action::ImplementTask { task_id });

    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));

    assert!(app.agent_picker().is_none());
    assert!(app.agent_run().is_none());
    assert!(app.take_agent_request().is_none());
}

#[test]
fn ctrl_x_cancels_a_running_session_once() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);

    assert!(app.handle_agent_key(KeyCode::Char('x'), KeyModifiers::CONTROL));

    assert_eq!(app.agent_run().unwrap().state, AgentRunState::Cancelling);
    assert_eq!(app.take_cancel_request(), Some(session));
    assert!(app.take_cancel_request().is_none());
}

#[test]
fn cancelling_while_starting_waits_for_the_session() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });

    assert!(app.handle_agent_key(KeyCode::Char('x'), KeyModifiers::CONTROL));
    assert!(app.take_cancel_request().is_none());

    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);

    assert_eq!(app.agent_run().unwrap().state, AgentRunState::Cancelling);
    assert_eq!(app.take_cancel_request(), Some(session));
}

#[test]
fn a_finished_turn_keeps_the_session_open_and_defers_the_note() {
    let (repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    repo.update_task_status(task_id, Status::InProgress)
        .unwrap();

    let run = crate::application::runs::begin(repo.as_ref(), task_id, "claude", session.as_str())
        .unwrap();
    app.finish_agent_turn(&finished(
        task_id,
        &session,
        run.id.unwrap(),
        "Implemented and tested.",
    ));

    let active = app.agent_run().expect("the session stays open");
    assert_eq!(active.state, AgentRunState::WaitingReply);
    assert_eq!(active.turn, 1);
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
    assert!(
        repo.list_task_notes(task_id).unwrap().is_empty(),
        "the note is written when the session closes, not per turn"
    );
    let runs = repo.list_agent_runs(task_id).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].status,
        AgentRunStatus::Running,
        "the registry finishes the row on close"
    );
}

#[test]
fn a_failed_turn_closes_the_session_and_clears_the_run() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);

    app.finish_agent_turn(&turn(
        task_id,
        &session,
        7,
        1,
        AgentRunOutcome::failed("the agent exited"),
        true,
    ));

    assert!(app.agent_run().is_none());
    assert!(app.agent_activity().is_empty());
}

#[test]
fn a_cancelled_turn_keeps_the_session_alive_for_a_follow_up() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    assert!(app.handle_agent_key(KeyCode::Char('x'), KeyModifiers::CONTROL));

    app.finish_agent_turn(&turn(
        task_id,
        &session,
        7,
        1,
        AgentRunOutcome::finished("cancelled"),
        false,
    ));

    let active = app.agent_run().expect("the session stays open");
    assert_eq!(active.state, AgentRunState::WaitingReply);
}

#[test]
fn a_late_finish_for_another_session_is_ignored() {
    let (repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    app.agent_session_started(SessionId::new("sess-1"), None);

    app.finish_agent_turn(&finished(
        task_id,
        &SessionId::new("sess-old"),
        0,
        "stale output",
    ));

    assert!(app.agent_run().is_some(), "the live run stays visible");
    assert!(repo.list_task_notes(task_id).unwrap().is_empty());
    assert!(repo.list_agent_runs(task_id).unwrap().is_empty());
}

#[test]
fn a_failed_launch_clears_the_run_and_reports_the_error() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });

    app.agent_start_failed("cannot start 'unused'");

    assert!(app.agent_run().is_none());
    assert_eq!(app.error(), Some("Cannot start 'unused'"));
}

#[test]
fn the_agent_panel_lists_persisted_history_and_closes_with_esc() {
    let (repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    let run = repo.begin_agent_run(task_id, "claude", "sess-1").unwrap();
    repo.finish_agent_run(
        run.id.unwrap(),
        AgentRunStatus::Finished,
        Some("end_turn"),
        "Agent run finished with claude (end_turn).",
        "Agent run finished with claude (end_turn).\n\nDone.",
    )
    .unwrap();

    app.open_agent_panel(task_id);
    assert!(app.is_agent_panel_open());
    let view = app.agent_panel_view().unwrap();
    assert_eq!(view.task_id, task_id);
    assert_eq!(view.history.len(), 1);
    assert_eq!(view.history[0].agent_profile, "claude");
    assert!(view.active.is_none());

    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.is_agent_panel_open());
}

#[test]
fn the_agent_panel_tracks_plan_tools_output_and_scroll() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    app.open_agent_panel(task_id);

    let notification = |update| AgentEvent {
        session: session.clone(),
        agent: "claude".to_string(),
        event: AcpEvent::Update(SessionUpdateNotification {
            session_id: session.clone(),
            update,
        }),
    };
    app.record_agent_event(notification(SessionUpdate::Plan {
        entries: vec![
            PlanEntry {
                content: "Read the task".to_string(),
                priority: "high".to_string(),
                status: "completed".to_string(),
            },
            PlanEntry {
                content: "Implement it".to_string(),
                priority: "high".to_string(),
                status: "in_progress".to_string(),
            },
        ],
    }));
    app.record_agent_event(notification(SessionUpdate::ToolCall {
        tool_call_id: "call-1".to_string(),
        title: Some("Run cargo test".to_string()),
        kind: Some(ToolKind::from("execute")),
        status: Some(ToolCallStatus::from("in_progress")),
        content: Vec::new(),
        locations: Vec::new(),
        raw_input: None,
    }));
    for line in ["first line\n", "second line\n", "third line\n"] {
        app.record_agent_event(notification(SessionUpdate::AgentMessageChunk {
            content: ContentBlock::text(line),
            message_id: None,
        }));
    }

    let activity = app.agent_activity().get(&session).unwrap();
    assert_eq!(activity.plan.len(), 2);
    assert_eq!(activity.plan[1].content, "Implement it");
    assert_eq!(activity.tools.len(), 1);
    assert_eq!(activity.tools[0].title, "Run cargo test");
    assert_eq!(activity.tools[0].kind, "execute");
    let view = app.agent_panel_view().unwrap();
    let active = view.active.expect("the run is live");
    assert_eq!(active.agent, "claude");
    assert!(active.output.contains("second line"), "{}", active.output);

    assert!(app.handle_agent_key(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.agent_panel_view().unwrap().scroll, 1);
    assert!(app.handle_agent_key(KeyCode::PageUp, KeyModifiers::NONE));
    assert_eq!(app.agent_panel_view().unwrap().scroll, 11);
    assert!(app.handle_agent_key(KeyCode::PageDown, KeyModifiers::NONE));
    assert_eq!(app.agent_panel_view().unwrap().scroll, 1);
    assert!(app.handle_agent_key(KeyCode::PageUp, KeyModifiers::NONE));
    assert_eq!(app.agent_panel_view().unwrap().scroll, 11);
    assert!(app.handle_agent_key(KeyCode::End, KeyModifiers::NONE));
    assert_eq!(app.agent_panel_view().unwrap().scroll, 0);
    // Ctrl+x still reaches the live run while the panel is open.
    assert!(app.handle_agent_key(KeyCode::Char('x'), KeyModifiers::CONTROL));
    assert!(app.is_agent_panel_open());
    assert_eq!(
        app.agent_run().unwrap().state,
        AgentRunState::Cancelling,
        "the panel does not swallow the cancel shortcut"
    );
    assert!(app.handle_agent_key(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(!app.is_agent_panel_open());
}

#[test]
fn closing_a_session_refreshes_an_open_panel() {
    let (repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    app.open_agent_panel(task_id);
    assert!(app.agent_panel_view().unwrap().history.is_empty());
    let run = repo
        .begin_agent_run(task_id, "claude", session.as_str())
        .unwrap();
    repo.finish_agent_run(
        run.id.unwrap(),
        AgentRunStatus::Finished,
        Some("end_turn"),
        "done",
        "done",
    )
    .unwrap();

    app.agent_session_closed(&crate::tui::events::AgentSessionClosed {
        session: session.clone(),
        task_id,
        status: AgentRunStatus::Finished,
        summary: "Agent run finished with claude (end_turn).".to_string(),
        turns: 1,
        finish_error: None,
    });

    let view = app.agent_panel_view().expect("the panel stays open");
    assert_eq!(view.history.len(), 1);
    assert_eq!(view.history[0].status, AgentRunStatus::Finished);
    assert!(view.active.is_none(), "the session closed");
    assert!(view.follow_up.is_none());
}

/// A permission request from `session` for `task_id`, and the receiver that
/// the agent-side handler would be waiting on.
fn permission(
    session: &str,
    task_id: i64,
    project_id: i64,
    kind: &str,
) -> (
    crate::tui::events::PermissionAsk,
    tokio::sync::oneshot::Receiver<Option<crate::acp::Decision>>,
) {
    let (reply, answer) = crate::tui::events::PermissionReply::new();
    let request = crate::acp::PermissionRequest::from_params(serde_json::json!({
        "sessionId": session,
        "toolCall": { "toolCallId": "call-1", "title": "Run the test suite", "kind": kind },
        "options": [
            { "optionId": "once", "name": "Allow once", "kind": "allow_once" },
            { "optionId": "always", "name": "Always", "kind": "allow_always" },
            { "optionId": "no", "name": "Reject", "kind": "reject_once" },
        ],
    }))
    .unwrap();
    let ask = crate::tui::events::PermissionAsk {
        session: SessionId::new(session),
        agent: "claude".to_string(),
        task_id,
        project_id,
        request,
        reply,
    };
    (ask, answer)
}

fn model_picker() -> ModelPicker {
    ModelPicker {
        config_id: "model".to_string(),
        current: Some("sonnet".to_string()),
        choices: vec![
            ModelChoice {
                value: None,
                label: "Agent default (sonnet)".to_string(),
                description: None,
            },
            ModelChoice {
                value: Some("sonnet".to_string()),
                label: "Sonnet".to_string(),
                description: None,
            },
            ModelChoice {
                value: Some("opus".to_string()),
                label: "Opus".to_string(),
                description: Some("Most capable".to_string()),
            },
        ],
    }
}

#[test]
fn a_model_picker_chooses_a_value_and_hands_it_to_the_loop() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    app.request_model_choice(session.clone(), model_picker());

    let picker = app.model_picker().expect("the picker opens");
    assert_eq!(picker.task_id, Some(task_id));
    assert_eq!(picker.selected, 0);
    assert_eq!(app.agent_run().unwrap().state, AgentRunState::ChoosingModel);

    app.handle_agent_key(KeyCode::Down, KeyModifiers::NONE);
    app.handle_agent_key(KeyCode::Down, KeyModifiers::NONE);
    assert_eq!(app.model_picker().unwrap().selected, 2);
    assert!(app.handle_agent_key(KeyCode::Enter, KeyModifiers::NONE));

    assert!(app.model_picker().is_none());
    assert_eq!(
        app.take_model_choice(),
        Some((session.clone(), Some("opus".to_string())))
    );
    app.agent_model_selected(&session, Some("opus".to_string()));
    assert_eq!(app.agent_run().unwrap().model.as_deref(), Some("opus"));
}

#[test]
fn cancelling_the_model_picker_closes_the_session_before_the_prompt() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    app.request_model_choice(session.clone(), model_picker());

    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.model_picker().is_none());
    assert!(app.take_model_choice().is_none(), "nothing is applied");
    assert_eq!(app.take_session_close(), Some(session));
}

#[test]
fn an_open_permission_dialog_takes_keys_until_answered() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    let (ask, mut answer) = permission("sess-1", task_id, 1, "execute");
    app.record_permission_ask(ask);

    let dialog = app.permission_dialog().expect("the dialog opens");
    assert_eq!(dialog.title, "Run the test suite");
    assert_eq!(dialog.waiting, 0);

    // Unrelated keys are swallowed, the agent keeps waiting.
    assert!(app.handle_agent_key(KeyCode::Char('z'), KeyModifiers::NONE));
    assert!(app.permission_dialog().is_some());
    assert!(answer.try_recv().is_err());

    // Down then Enter picks the second choice, "allow always".
    app.handle_agent_key(KeyCode::Down, KeyModifiers::NONE);
    app.handle_agent_key(KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        answer.try_recv().unwrap(),
        Some(crate::acp::Decision::AllowAlways)
    );
    assert!(app.permission_dialog().is_none());
}

#[test]
fn allow_once_and_deny_answer_the_agent_without_writing_task_notes() {
    let (repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    let (first, mut first_answer) = permission("sess-1", task_id, 1, "execute");
    let (second, mut second_answer) = permission("sess-1", task_id, 1, "edit");
    app.record_permission_ask(first);
    app.record_permission_ask(second);
    assert_eq!(app.permission_dialog().unwrap().waiting, 1);

    app.handle_agent_key(KeyCode::Char('o'), KeyModifiers::NONE);
    assert_eq!(
        first_answer.try_recv().unwrap(),
        Some(crate::acp::Decision::AllowOnce)
    );
    // The next request moves to the front of the dialog.
    assert_eq!(app.permission_dialog().unwrap().tool_kind, "edit");

    app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(
        second_answer.try_recv().unwrap(),
        Some(crate::acp::Decision::Deny)
    );

    // Permission decisions are operational detail: they belong to the run
    // transcript, never to the task notes.
    let notes = crate::application::notes::list(repo.as_ref(), task_id).unwrap();
    assert!(notes.is_empty(), "{notes:?}");
}

#[test]
fn allow_always_stores_a_rule_that_answers_the_next_matching_request() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    let (first, mut first_answer) = permission("sess-1", task_id, 7, "execute");
    app.record_permission_ask(first);
    app.handle_agent_key(KeyCode::Char('a'), KeyModifiers::NONE);
    assert_eq!(
        first_answer.try_recv().unwrap(),
        Some(crate::acp::Decision::AllowAlways)
    );
    assert_eq!(app.allowlist_len(), 1);

    // Same project, agent and kind: no dialog, answered at once.
    let (again, mut again_answer) = permission("sess-1", task_id, 7, "execute");
    app.record_permission_ask(again);
    assert!(app.permission_dialog().is_none());
    assert_eq!(
        again_answer.try_recv().unwrap(),
        Some(crate::acp::Decision::AllowOnce)
    );

    // Another project still asks.
    let (other, _other_answer) = permission("sess-1", task_id, 8, "execute");
    app.record_permission_ask(other);
    assert!(app.permission_dialog().is_some());
}

#[test]
fn a_full_allowlist_allows_once_and_says_so() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    for index in 0..crate::acp::permissions::MAX_RULES {
        app.allowlist
            .allow_always(crate::acp::Rule {
                project_id: 99,
                agent: format!("agent-{index}"),
                tool_kind: "edit".to_string(),
            })
            .unwrap();
    }
    let (ask, mut answer) = permission("sess-1", task_id, 1, "execute");
    app.record_permission_ask(ask);
    app.handle_agent_key(KeyCode::Char('a'), KeyModifiers::NONE);

    assert_eq!(
        answer.try_recv().unwrap(),
        Some(crate::acp::Decision::AllowOnce)
    );
    assert_eq!(app.allowlist_len(), crate::acp::permissions::MAX_RULES);
    assert!(
        app.toasts()
            .current()
            .is_some_and(|toast| toast.message.contains("at most"))
    );
}

#[test]
fn ctrl_x_cancels_the_run_and_the_agent_gets_no_answer() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    app.agent_session_started(SessionId::new("sess-1"), None);
    let (ask, mut answer) = permission("sess-1", task_id, 1, "execute");
    app.record_permission_ask(ask);

    assert!(app.handle_agent_key(KeyCode::Char('x'), KeyModifiers::CONTROL));

    assert!(app.permission_dialog().is_none());
    // The reply was dropped with the request: the handler sees a cancellation.
    assert!(matches!(
        answer.try_recv(),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed)
    ));
}

#[test]
fn the_follow_up_box_edits_and_queues_while_the_agent_works() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);

    assert!(app.handle_agent_key(KeyCode::Char('i'), KeyModifiers::NONE));
    assert!(app.agent_panel_view().unwrap().follow_up.unwrap().focused);
    for character in "add tests".chars() {
        assert!(app.handle_agent_key(KeyCode::Char(character), KeyModifiers::NONE));
    }
    assert_eq!(
        app.agent_panel_view().unwrap().follow_up.unwrap().text,
        "add tests"
    );
    assert!(app.handle_agent_key(KeyCode::Left, KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(
        app.agent_panel_view().unwrap().follow_up.unwrap().text,
        "add tess"
    );

    assert!(app.handle_agent_key(KeyCode::Enter, KeyModifiers::NONE));

    assert_eq!(
        app.take_follow_up(),
        Some((session.clone(), "add tess".to_string()))
    );
    assert!(app.take_follow_up().is_none());
    let run = app.agent_run().unwrap();
    assert_eq!(run.queued, 1);
    assert_eq!(run.state, AgentRunState::Running);
    let output = app.agent_panel_view().unwrap().active.unwrap().output;
    assert!(output.contains("[user] add tess"), "{output}");

    // The queued follow-up starts a new turn: the queue drains.
    app.agent_turn_started(&crate::tui::events::AgentTurnStarted {
        session: session.clone(),
        agent: "claude".to_string(),
        task_id,
        turn: 2,
    });
    assert_eq!(app.agent_run().unwrap().turn, 2);
    assert_eq!(app.agent_run().unwrap().queued, 0);
}

#[test]
fn leaving_the_panel_keeps_the_unsent_follow_up_draft() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    app.agent_session_started(SessionId::new("sess-1"), None);

    assert!(app.handle_agent_key(KeyCode::Char('i'), KeyModifiers::NONE));
    for character in "half a thought".chars() {
        assert!(app.handle_agent_key(KeyCode::Char(character), KeyModifiers::NONE));
    }
    // The first Esc leaves the composer; the second one leaves the screen.
    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.is_agent_panel_open());

    app.open_agent_panel(task_id);
    let follow_up = app
        .agent_panel_view()
        .unwrap()
        .follow_up
        .expect("the live session keeps its composer");
    assert_eq!(follow_up.text, "half a thought");
    assert_eq!(follow_up.cursor, "half a thought".chars().count());
    assert!(!follow_up.focused, "reopening starts unfocused");
}

#[test]
fn the_panel_breadcrumb_names_the_task_and_goes_away_on_esc() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });

    let crumbs = app.breadcrumb();
    assert!(
        crumbs
            .last()
            .is_some_and(|crumb| crumb.contains(&task_id.to_string())),
        "{crumbs:?}"
    );
    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(
        !app.breadcrumb()
            .iter()
            .any(|crumb| crumb.contains(&task_id.to_string()))
    );
}

#[test]
fn the_live_conversation_attributes_pmp_agent_and_user_messages() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    app.record_agent_event(chunk(session.as_str(), "first line\n"));
    app.record_agent_event(chunk(session.as_str(), "second line\n"));

    let view = app.agent_panel_view().unwrap();
    let messages = view.active.unwrap().messages;
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[0].actor, crate::tui::transcript::Actor::Pmp);
    assert!(messages[0].text.contains("task"));
    assert_eq!(messages[1].actor, crate::tui::transcript::Actor::Agent);
    assert_eq!(messages[1].text, "first line\nsecond line\n");

    assert!(app.handle_agent_key(KeyCode::Char('i'), KeyModifiers::NONE));
    for character in "please continue".chars() {
        app.handle_agent_key(KeyCode::Char(character), KeyModifiers::NONE);
    }
    assert!(app.handle_agent_key(KeyCode::Enter, KeyModifiers::NONE));
    let view = app.agent_panel_view().unwrap();
    let messages = view.active.unwrap().messages;
    assert_eq!(
        messages.last().unwrap().actor,
        crate::tui::transcript::Actor::User
    );
    assert_eq!(messages.last().unwrap().text, "please continue");
}

#[test]
fn a_follow_up_sent_after_a_turn_starts_the_next_one_immediately() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    app.finish_agent_turn(&finished(task_id, &session, 7, "first turn"));
    assert_eq!(app.agent_run().unwrap().state, AgentRunState::WaitingReply);

    assert!(app.handle_agent_key(KeyCode::Char('i'), KeyModifiers::NONE));
    for character in "why?".chars() {
        app.handle_agent_key(KeyCode::Char(character), KeyModifiers::NONE);
    }
    assert!(app.handle_agent_key(KeyCode::Enter, KeyModifiers::NONE));

    assert_eq!(app.take_follow_up(), Some((session, "why?".to_string())));
    let run = app.agent_run().unwrap();
    assert_eq!(run.state, AgentRunState::Running);
    assert_eq!(run.queued, 0, "an idle session sends immediately");
}

#[test]
fn ctrl_d_asks_the_loop_to_close_the_session_and_esc_keeps_it() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);

    assert!(app.handle_agent_key(KeyCode::Char('i'), KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.agent_panel_view().unwrap().follow_up.unwrap().focused);
    assert!(app.is_agent_panel_open());

    assert!(app.handle_agent_key(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert_eq!(app.take_session_close(), Some(session));
    assert!(app.take_session_close().is_none());

    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.is_agent_panel_open());
    assert!(
        app.agent_run().is_some(),
        "hiding the panel keeps the session"
    );
}

#[test]
fn a_follow_up_that_cannot_be_sent_clears_the_closed_run() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    app.agent_session_started(SessionId::new("sess-1"), None);
    app.open_agent_panel(task_id);

    app.agent_follow_up_failed("the agent session is closed");

    assert!(app.agent_run().is_none());
    assert!(app.agent_panel_view().unwrap().active.is_none());
    assert_eq!(app.error(), Some("The agent session is closed"));
}

/// A finished run of a task whose worktree is kept for review, as a real
/// launch leaves it. Returns the run id and its worktree directory.
fn kept_run(
    repo: &Arc<StubRepository>,
    task_id: i64,
    worktrees: &std::path::Path,
    draft: bool,
) -> (i64, std::path::PathBuf) {
    use crate::application::runs;
    let prepared = runs::prepare(repo.as_ref(), task_id).unwrap();
    let run = runs::begin(repo.as_ref(), task_id, "claude", "sess-keep").unwrap();
    let run_id = run.id.unwrap();
    let workspace = runs::provision(repo.as_ref(), run_id, &prepared, worktrees).unwrap();
    // The agent committed its work; `draft` leaves some of it unsaved too.
    std::fs::write(workspace.path.join("feature.txt"), "work\n").unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&workspace.path)
            .args([
                "-c",
                "user.name=PMP Test",
                "-c",
                "user.email=pmp@example.test",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
    };
    git(&["add", "feature.txt"]);
    git(&["commit", "-q", "-m", "agent work"]);
    if draft {
        std::fs::write(workspace.path.join("draft.txt"), "wip\n").unwrap();
    }
    runs::fail_run(repo.as_ref(), run_id, "claude", "stopped").unwrap();
    (run_id, workspace.path)
}

/// Opens the history overlay of the task's panel with the kept run selected.
fn history_panel(app: &mut App, task_id: i64) {
    app.open_agent_panel(task_id);
    assert!(app.handle_agent_key(KeyCode::Char('h'), KeyModifiers::NONE));
    assert!(app.agent_panel_view().unwrap().history_open);
}

#[test]
fn the_history_overlay_cleans_up_a_kept_worktree_only_after_a_yes() {
    let (repo, mut app, workspace, task_id) = clean_agent_app();
    let worktrees = tempfile::tempdir().unwrap();
    let (run_id, path) = kept_run(&repo, task_id, worktrees.path(), false);
    history_panel(&mut app, task_id);

    app.handle_agent_key(KeyCode::Char('c'), KeyModifiers::NONE);
    assert!(!app.agent_panel_view().unwrap().history_open);
    let question = app.agent_panel_view().unwrap().cleanup.unwrap().to_string();
    assert!(
        question.contains("worktree") && question.contains("kept"),
        "{question}"
    );
    assert!(path.is_dir(), "opening the question removes nothing");

    // `b` decides whether the branch goes too; `n` keeps everything.
    app.handle_agent_key(KeyCode::Char('b'), KeyModifiers::NONE);
    assert!(
        app.agent_panel_view()
            .unwrap()
            .cleanup
            .unwrap()
            .contains("worktree and branch")
    );
    app.handle_agent_key(KeyCode::Char('n'), KeyModifiers::NONE);
    assert!(app.agent_panel_view().unwrap().cleanup.is_none());
    assert!(path.is_dir());

    assert!(app.handle_agent_key(KeyCode::Char('h'), KeyModifiers::NONE));
    app.handle_agent_key(KeyCode::Char('c'), KeyModifiers::NONE);
    app.handle_agent_key(KeyCode::Char('y'), KeyModifiers::NONE);
    assert!(app.agent_panel_view().unwrap().cleanup.is_none());
    assert!(!path.exists(), "the worktree is removed");
    let state = repo.get_agent_run(run_id).unwrap().workspace.unwrap().state;
    assert_eq!(state, crate::domain::agent_run::CleanupState::Removed);
    drop(workspace);
}

#[test]
fn uncommitted_work_needs_a_second_yes_before_it_is_discarded() {
    let (repo, mut app, workspace, task_id) = clean_agent_app();
    let worktrees = tempfile::tempdir().unwrap();
    let (run_id, path) = kept_run(&repo, task_id, worktrees.path(), true);
    history_panel(&mut app, task_id);

    app.handle_agent_key(KeyCode::Char('c'), KeyModifiers::NONE);
    app.handle_agent_key(KeyCode::Char('y'), KeyModifiers::NONE);
    let question = app.agent_panel_view().unwrap().cleanup.unwrap().to_string();
    assert!(question.contains("uncommitted"), "{question}");
    assert!(question.contains("discard"), "{question}");
    assert!(
        path.join("draft.txt").exists(),
        "the first yes removes nothing"
    );

    app.handle_agent_key(KeyCode::Char('y'), KeyModifiers::NONE);
    assert!(!path.exists());
    assert_eq!(
        repo.get_agent_run(run_id).unwrap().workspace.unwrap().state,
        crate::domain::agent_run::CleanupState::Removed
    );
    drop(workspace);
}

#[test]
fn cleanup_is_blocked_while_the_selected_run_is_the_reopened_idle_session() {
    let (repo, mut app, workspace, task_id) = clean_agent_app();
    let worktrees = tempfile::tempdir().unwrap();
    let (run_id, path) = kept_run(&repo, task_id, worktrees.path(), false);
    let prepared =
        crate::application::runs::prepare_resume(repo.as_ref(), run_id, &app.agent_profiles)
            .expect("the kept run can be reopened");
    let session = SessionId::new("sess-keep");
    let resumed = crate::tui::sessions::ResumedRun {
        session: session.clone(),
        run_id,
        task_id,
        model: None,
        warning: None,
        replay: Vec::new(),
    };
    app.agent_session_resumed(&prepared, &resumed);
    history_panel(&mut app, task_id);

    app.handle_agent_key(KeyCode::Char('c'), KeyModifiers::NONE);

    assert!(app.agent_panel_view().unwrap().cleanup.is_none());
    let error = app.error().unwrap_or_default();
    assert!(
        error.contains("open agent session") && error.contains("close"),
        "{error}"
    );
    assert!(path.is_dir(), "the open session keeps its worktree");
    assert_eq!(
        repo.get_agent_run(run_id).unwrap().workspace.unwrap().state,
        crate::domain::agent_run::CleanupState::Retained
    );

    // Closing the session without sending a follow-up frees the worktree for
    // the normal explicit cleanup.
    let row = repo.get_agent_run(run_id).unwrap();
    app.agent_session_closed(&crate::tui::events::AgentSessionClosed {
        session,
        task_id,
        status: row.status,
        summary: "closed without new turns".to_string(),
        turns: 0,
        finish_error: None,
    });
    history_panel(&mut app, task_id);
    app.handle_agent_key(KeyCode::Char('c'), KeyModifiers::NONE);
    assert!(app.agent_panel_view().unwrap().cleanup.is_some());
    app.handle_agent_key(KeyCode::Char('y'), KeyModifiers::NONE);
    assert!(
        !path.exists(),
        "cleanup is available after the session closes"
    );
    assert_eq!(
        repo.get_agent_run(run_id).unwrap().workspace.unwrap().state,
        crate::domain::agent_run::CleanupState::Removed
    );
    drop(workspace);
}

#[test]
fn a_run_in_progress_is_explained_instead_of_cleaned() {
    let (repo, mut app, workspace, task_id) = clean_agent_app();
    let worktrees = tempfile::tempdir().unwrap();
    let prepared = crate::application::runs::prepare(repo.as_ref(), task_id).unwrap();
    let run = crate::application::runs::begin(repo.as_ref(), task_id, "claude", "live").unwrap();
    crate::application::runs::provision(
        repo.as_ref(),
        run.id.unwrap(),
        &prepared,
        worktrees.path(),
    )
    .unwrap();
    history_panel(&mut app, task_id);

    app.handle_agent_key(KeyCode::Char('c'), KeyModifiers::NONE);

    assert!(app.agent_panel_view().unwrap().cleanup.is_none());
    assert!(app.error().unwrap_or_default().contains("still running"));
    drop(workspace);
}

/// A ready app whose project is a real checkout, so cleanup can run git.
fn clean_agent_app() -> (Arc<StubRepository>, App, tempfile::TempDir, i64) {
    let (repo, app, task_id, workspace) = ready_app(&[("claude", "true")]);
    (repo, app, workspace, task_id)
}

#[test]
fn r_prepares_the_selected_run_from_the_history_overlay_and_historical_view() {
    let (repo, mut app, workspace, task_id) = clean_agent_app();
    let worktrees = tempfile::tempdir().unwrap();
    let (run_id, path) = kept_run(&repo, task_id, worktrees.path(), false);

    history_panel(&mut app, task_id);
    assert!(app.handle_agent_key(KeyCode::Char('r'), KeyModifiers::NONE));
    assert!(
        !app.agent_panel_view().unwrap().history_open,
        "pressing r leaves the overlay"
    );
    let prepared = app.take_agent_resume().expect("the reopen is queued");
    assert_eq!(prepared.run_id, run_id);
    assert_eq!(prepared.task_id, task_id);
    assert_eq!(prepared.agent, "claude");
    assert_eq!(prepared.session_id, "sess-keep");
    assert_eq!(prepared.workspace, path);
    assert!(app.take_agent_resume().is_none(), "consumed once");

    app.open_agent_panel(task_id);
    let view = app.agent_panel_view().unwrap();
    assert!(!view.show_live);
    assert!(!view.history_open);
    assert!(app.handle_agent_key(KeyCode::Char('r'), KeyModifiers::NONE));
    assert!(app.take_agent_resume().is_some());
    drop(workspace);
}

#[test]
fn reopening_rejects_an_active_session_worktree_profile_and_done_task() {
    // An active session blocks reopening even if the selected history run is
    // otherwise resumable.
    let (repo, mut app, workspace, task_id) = clean_agent_app();
    let worktrees = tempfile::tempdir().unwrap();
    let _ = kept_run(&repo, task_id, worktrees.path(), false);
    app.dispatch(Action::ImplementTask { task_id });
    assert!(app.agent_run().is_some());
    app.open_agent_panel(task_id);
    assert!(app.handle_agent_key(KeyCode::Char('h'), KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Char('r'), KeyModifiers::NONE));
    assert!(app.take_agent_resume().is_none());
    assert!(
        app.error().unwrap_or_default().contains("already active"),
        "{:?}",
        app.error()
    );
    drop(workspace);

    // A deleted worktree directory is rejected.
    let (repo, mut app, workspace, task_id) = clean_agent_app();
    let worktrees = tempfile::tempdir().unwrap();
    let (_run_id, path) = kept_run(&repo, task_id, worktrees.path(), false);
    std::fs::remove_dir_all(&path).unwrap();
    history_panel(&mut app, task_id);
    assert!(app.handle_agent_key(KeyCode::Char('r'), KeyModifiers::NONE));
    assert!(app.take_agent_resume().is_none());
    assert!(
        app.error().unwrap_or_default().contains("no longer exists"),
        "{:?}",
        app.error()
    );
    drop(workspace);

    // A cleaned-up run is no longer retained.
    let (repo, mut app, workspace, task_id) = clean_agent_app();
    let worktrees = tempfile::tempdir().unwrap();
    let (run_id, _path) = kept_run(&repo, task_id, worktrees.path(), false);
    crate::application::runs::cleanup(
        repo.as_ref(),
        run_id,
        crate::application::runs::CleanupOptions::default(),
    )
    .unwrap();
    history_panel(&mut app, task_id);
    assert!(app.handle_agent_key(KeyCode::Char('r'), KeyModifiers::NONE));
    assert!(app.take_agent_resume().is_none());
    assert!(
        app.error().unwrap_or_default().contains("retained"),
        "{:?}",
        app.error()
    );
    drop(workspace);

    // The saved profile is no longer configured.
    let (repo, mut app, task_id, _workspace) = ready_app(&[]);
    let worktrees = tempfile::tempdir().unwrap();
    let _ = kept_run(&repo, task_id, worktrees.path(), false);
    history_panel(&mut app, task_id);
    assert!(app.handle_agent_key(KeyCode::Char('r'), KeyModifiers::NONE));
    assert!(app.take_agent_resume().is_none());
    let error = app.error().unwrap_or_default();
    assert!(
        error.contains("claude") && error.contains("not configured"),
        "{error}"
    );

    // A done task must be reopened first.
    let (repo, mut app, workspace, task_id) = clean_agent_app();
    let worktrees = tempfile::tempdir().unwrap();
    let _ = kept_run(&repo, task_id, worktrees.path(), false);
    repo.update_task_status(task_id, Status::Done).unwrap();
    history_panel(&mut app, task_id);
    assert!(app.handle_agent_key(KeyCode::Char('r'), KeyModifiers::NONE));
    assert!(app.take_agent_resume().is_none());
    let error = app.error().unwrap_or_default();
    assert!(
        error.contains("already done") && error.contains("reopen it"),
        "{error}"
    );
    drop(workspace);
}

#[test]
fn reopening_rejects_a_row_that_is_still_running() {
    let (repo, mut app, workspace, task_id) = clean_agent_app();
    let worktrees = tempfile::tempdir().unwrap();
    let prepared = crate::application::runs::prepare(repo.as_ref(), task_id).unwrap();
    let run =
        crate::application::runs::begin(repo.as_ref(), task_id, "claude", "sess-live").unwrap();
    crate::application::runs::provision(
        repo.as_ref(),
        run.id.unwrap(),
        &prepared,
        worktrees.path(),
    )
    .unwrap();
    history_panel(&mut app, task_id);
    assert!(app.handle_agent_key(KeyCode::Char('r'), KeyModifiers::NONE));
    assert!(app.take_agent_resume().is_none());
    assert!(
        app.error().unwrap_or_default().contains("still running"),
        "{:?}",
        app.error()
    );
    drop(workspace);
}

#[test]
fn a_rejected_follow_up_leaves_the_session_open_and_idle() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    app.finish_agent_turn(&finished(task_id, &session, 7, "Done."));
    assert_eq!(app.agent_run().unwrap().state, AgentRunState::WaitingReply);

    app.agent_follow_up_rejected("the run row cannot be reopened");

    assert!(app.agent_run().is_some(), "the session stays open");
    assert_eq!(app.agent_run().unwrap().state, AgentRunState::WaitingReply);
    assert_eq!(app.error(), Some("The run row cannot be reopened"));
}

/// Sends a task to an agent and leaves the session waiting for a reply.
fn waiting_app(
    timeout: std::time::Duration,
) -> (
    Arc<StubRepository>,
    App,
    i64,
    SessionId,
    Arc<std::sync::atomic::AtomicU64>,
    tempfile::TempDir,
) {
    let (repo, mut app, task_id, workspace) = ready_app(&[("claude", "unused")]);
    let clock = manual_clock(&mut app);
    app.set_agent_idle_timeout(timeout);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    repo.update_task_status(task_id, Status::InProgress)
        .unwrap();
    let _ = app.take_agent_request();
    app.finish_agent_turn(&finished(task_id, &session, 7, "Done."));
    (repo, app, task_id, session, clock, workspace)
}

#[test]
fn an_idle_session_closes_when_its_timeout_expires() {
    let (_repo, mut app, _task_id, session, clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));

    set_millis(&clock, 9_999);
    app.tick();
    assert_eq!(app.take_session_close(), None, "not yet");

    set_millis(&clock, 10_000);
    app.tick();
    assert_eq!(app.take_session_close(), Some(session.clone()));
    assert!(!app.can_reply(), "the closing session takes no follow-ups");

    // Ticking again and closing a session that is already gone stays
    // idempotent: no second close request and no second run.
    app.tick();
    assert_eq!(app.take_session_close(), None);
    app.agent_session_missing(&session);
    assert!(app.agent_run().is_none());
    assert!(app.take_agent_request().is_none());
}

#[test]
fn a_zero_timeout_keeps_the_session_open() {
    let (_repo, mut app, _task_id, _session, clock, _workspace) =
        waiting_app(std::time::Duration::ZERO);

    set_millis(&clock, 60 * 60 * 1000);
    app.tick();
    assert_eq!(app.take_session_close(), None);
    assert!(app.can_reply());
}

#[test]
fn a_focused_composer_or_a_draft_pauses_the_countdown() {
    let (_repo, mut app, _task_id, _session, clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));

    assert!(app.handle_agent_key(KeyCode::Char('i'), KeyModifiers::NONE));
    for character in "half a thought".chars() {
        app.handle_agent_key(KeyCode::Char(character), KeyModifiers::NONE);
    }
    set_millis(&clock, 5_000);
    app.tick();

    for millis in [9_000, 20_000] {
        set_millis(&clock, millis);
        app.tick();
        assert_eq!(app.take_session_close(), None, "paused at {millis}");
    }

    // Clear the draft and leave the composer: the countdown resumes where it
    // stopped instead of restarting, so the user keeps the time already used.
    for _ in 0.."half a thought".chars().count() {
        app.handle_agent_key(KeyCode::Backspace, KeyModifiers::NONE);
    }
    app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE);
    set_millis(&clock, 25_000);
    app.tick();
    assert_eq!(app.take_session_close(), None, "the deadline moved to 35s");

    set_millis(&clock, 35_000);
    app.tick();
    assert!(app.take_session_close().is_some());
}

#[test]
fn a_follow_up_cancels_the_idle_countdown() {
    let (_repo, mut app, _task_id, _session, clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));

    app.handle_agent_key(KeyCode::Char('i'), KeyModifiers::NONE);
    for character in "keep going".chars() {
        app.handle_agent_key(KeyCode::Char(character), KeyModifiers::NONE);
    }
    app.handle_agent_key(KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.take_follow_up().is_some());

    set_millis(&clock, 60_000);
    app.tick();
    assert_eq!(app.take_session_close(), None);
    assert_eq!(app.agent_run().unwrap().state, AgentRunState::Running);
}

#[test]
fn keeping_the_session_open_disables_its_countdown() {
    let (_repo, mut app, _task_id, _session, clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));

    assert!(app.handle_agent_key(KeyCode::Char('o'), KeyModifiers::NONE));
    let view = app.agent_panel_view().unwrap();
    let idle = view
        .active
        .unwrap()
        .idle
        .expect("the idle state is visible");
    assert!(idle.keep_open);

    // The same action works from the strip, without opening the detail.
    app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.handle_agent_key(KeyCode::Char('o'), KeyModifiers::NONE));

    set_millis(&clock, 60_000);
    app.tick();
    assert_eq!(app.take_session_close(), None);
    assert!(app.can_reply());
}

#[test]
fn an_idle_session_can_be_closed_from_outside_its_detail() {
    let (_repo, mut app, _task_id, session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));

    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.is_agent_panel_open());
    assert!(app.handle_agent_key(KeyCode::Char('d'), KeyModifiers::CONTROL));

    assert_eq!(app.take_session_close(), Some(session));
}

#[test]
fn a_permission_or_a_queued_follow_up_never_triggers_the_idle_close() {
    let (_repo, mut app, _task_id, _session, clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));

    app.active_run.as_mut().unwrap().state = AgentRunState::WaitingPermission;
    set_millis(&clock, 60_000);
    app.tick();
    assert_eq!(app.take_session_close(), None);

    let run = app.active_run.as_mut().unwrap();
    run.state = AgentRunState::Running;
    run.queued = 1;
    app.tick();
    assert_eq!(app.take_session_close(), None);
}

#[test]
fn starting_another_task_from_a_waiting_session_asks_first() {
    let (repo, mut app, task_id, session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));
    let task = repo.get_task(task_id).unwrap();
    let next = repo
        .create_task(
            task.project_id,
            task.version_id,
            "Implement C24",
            "## Context\n\nctx\n\n## Requirements\n\nreq\n\n## Benefits\n\nben",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();

    app.dispatch(Action::ImplementTask { task_id: next });
    let question = app.agent_confirmation().expect("the user must decide");
    assert!(question.contains(&format!("#{next}")), "{question}");
    assert_eq!(app.agent_run().unwrap().task_id, task_id);

    assert!(app.handle_agent_key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(app.take_session_close(), Some(session.clone()));
    assert!(
        app.take_agent_request().is_none(),
        "the next run waits for the close"
    );

    app.agent_session_closed(&crate::tui::events::AgentSessionClosed {
        session,
        task_id,
        status: AgentRunStatus::Finished,
        summary: "closed".to_string(),
        turns: 1,
        finish_error: None,
    });
    let active = app.agent_run().expect("the queued task starts");
    assert_eq!(active.task_id, next);
    assert_eq!(active.state, AgentRunState::Starting);
    assert_eq!(app.take_agent_request().unwrap().prepared.task_id, next);
}

#[test]
fn starting_another_task_while_the_agent_works_is_refused() {
    let (repo, mut app, task_id, _session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));
    app.active_run.as_mut().unwrap().state = AgentRunState::Running;
    let task = repo.get_task(task_id).unwrap();
    let next = repo
        .create_task(
            task.project_id,
            task.version_id,
            "Implement C25",
            "ctx",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();

    app.dispatch(Action::ImplementTask { task_id: next });

    assert!(app.agent_confirmation().is_none());
    assert!(
        app.error()
            .is_some_and(|error| error.contains("in progress"))
    );
    assert_eq!(app.agent_run().unwrap().task_id, task_id);
}

#[test]
fn the_user_marking_done_closes_a_waiting_session_first() {
    let (repo, mut app, task_id, session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));
    let task = repo.get_task(task_id).unwrap();
    app.dispatch(Action::Navigate(Screen::ProjectDashboard {
        project_id: task.project_id,
    }));

    app.dispatch(Action::UpdateTaskStatus {
        task_id,
        new_status: Status::Done,
    });

    assert_eq!(app.take_session_close(), Some(session.clone()));
    assert_eq!(
        repo.get_task(task_id).unwrap().status,
        Status::InReview,
        "the status waits for the orderly close"
    );

    app.agent_session_closed(&crate::tui::events::AgentSessionClosed {
        session,
        task_id,
        status: AgentRunStatus::Finished,
        summary: "closed".to_string(),
        turns: 1,
        finish_error: None,
    });

    assert_eq!(repo.get_task(task_id).unwrap().status, Status::Done);
    assert!(app.agent_run().is_none());
}

#[test]
fn the_user_marking_done_while_the_agent_works_asks_first() {
    let (repo, mut app, task_id, session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));
    let task = repo.get_task(task_id).unwrap();
    app.dispatch(Action::Navigate(Screen::ProjectDashboard {
        project_id: task.project_id,
    }));
    app.active_run.as_mut().unwrap().state = AgentRunState::Running;
    app.active_run.as_mut().unwrap().queued = 1;

    app.dispatch(Action::UpdateTaskStatus {
        task_id,
        new_status: Status::Done,
    });

    let question = app
        .agent_confirmation()
        .expect("the turn must be confirmed");
    assert!(question.contains("cancels the turn"), "{question}");
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
    assert_eq!(app.agent_run().unwrap().state, AgentRunState::Running);

    assert!(app.handle_agent_key(KeyCode::Char('n'), KeyModifiers::NONE));
    assert!(app.agent_confirmation().is_none());
    assert_eq!(
        app.take_session_close(),
        None,
        "rejecting does not interrupt"
    );
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);

    app.dispatch(Action::UpdateTaskStatus {
        task_id,
        new_status: Status::Done,
    });
    assert!(app.handle_agent_key(KeyCode::Char('y'), KeyModifiers::NONE));

    assert_eq!(app.take_session_close(), Some(session.clone()));
    assert!(!app.can_reply(), "queued follow-ups are blocked");
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);

    app.agent_session_closed(&crate::tui::events::AgentSessionClosed {
        session,
        task_id,
        status: AgentRunStatus::Cancelled,
        summary: "cancelled".to_string(),
        turns: 1,
        finish_error: None,
    });
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::Done);
}

#[test]
fn a_failed_run_finish_does_not_apply_a_deferred_done_or_claim_success() {
    let (repo, mut app, task_id, session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));
    let task = repo.get_task(task_id).unwrap();
    app.dispatch(Action::Navigate(Screen::ProjectDashboard {
        project_id: task.project_id,
    }));
    app.dispatch(Action::UpdateTaskStatus {
        task_id,
        new_status: Status::Done,
    });
    assert!(app.take_session_close().is_some());

    app.agent_session_closed(&crate::tui::events::AgentSessionClosed {
        session,
        task_id,
        status: AgentRunStatus::Finished,
        summary: "closed".to_string(),
        turns: 1,
        finish_error: Some("database is busy".to_string()),
    });

    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
    assert!(
        app.error()
            .is_some_and(|error| error.contains("could not be finished")),
        "{:?}",
        app.error()
    );
}

#[test]
fn awaiting_review_is_exposed_only_for_an_idle_in_review_turn() {
    let (repo, mut app, task_id, session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));
    assert!(app.agent_panel_view().unwrap().awaiting_review);

    // A working turn is not idle.
    app.active_run.as_mut().unwrap().state = AgentRunState::Running;
    assert!(!app.agent_panel_view().unwrap().awaiting_review);
    app.active_run.as_mut().unwrap().state = AgentRunState::WaitingReply;

    // A closing session no longer offers the shortcut.
    app.active_run.as_mut().unwrap().closing = true;
    assert!(!app.agent_panel_view().unwrap().awaiting_review);
    app.active_run.as_mut().unwrap().closing = false;

    // The repository status is authoritative.
    repo.update_task_status(task_id, Status::InProgress)
        .unwrap();
    assert!(!app.agent_panel_view().unwrap().awaiting_review);
    repo.update_task_status(task_id, Status::InReview).unwrap();
    assert!(app.agent_panel_view().unwrap().awaiting_review);

    // A cancelled turn is not awaiting acceptance, even if the stored task
    // happens to still be in review.
    app.agent_turn_started(&crate::tui::events::AgentTurnStarted {
        session: session.clone(),
        agent: "claude".to_string(),
        task_id,
        turn: 2,
    });
    app.finish_agent_turn(&turn(
        task_id,
        &session,
        7,
        2,
        crate::tui::events::AgentRunOutcome::finished("cancelled"),
        false,
    ));
    assert_eq!(app.agent_run().unwrap().state, AgentRunState::WaitingReply);
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
    assert!(!app.agent_panel_view().unwrap().awaiting_review);
}

#[test]
fn y_accepts_the_work_and_marks_the_task_done_after_closing() {
    let (repo, mut app, task_id, session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));
    assert!(app.agent_panel_view().unwrap().awaiting_review);

    assert!(app.handle_agent_key(KeyCode::Char('y'), KeyModifiers::NONE));

    assert_eq!(app.take_session_close(), Some(session.clone()));
    assert_eq!(
        repo.get_task(task_id).unwrap().status,
        Status::InReview,
        "the task is marked done only after the session closes"
    );
    assert!(!app.agent_panel_view().unwrap().awaiting_review);

    app.agent_session_closed(&crate::tui::events::AgentSessionClosed {
        session,
        task_id,
        status: AgentRunStatus::Finished,
        summary: "closed".to_string(),
        turns: 2,
        finish_error: None,
    });

    assert_eq!(repo.get_task(task_id).unwrap().status, Status::Done);
    assert!(app.agent_run().is_none());
    assert_eq!(app.error(), None);
    assert!(
        app.toasts()
            .iter()
            .any(|toast| toast.message.contains("Status set to Done")),
        "{:?}",
        app.toasts()
            .iter()
            .map(|toast| toast.message.as_str())
            .collect::<Vec<_>>()
    );
}

#[test]
fn y_does_not_accept_from_the_composer_or_other_panel_modes() {
    let (repo, mut app, task_id, _session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));

    // History overlay handles the key itself.
    assert!(app.handle_agent_key(KeyCode::Char('h'), KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert!(app.agent_panel_view().unwrap().history_open);
    assert_eq!(app.take_session_close(), None);
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));

    // In the composer y is ordinary text.
    assert!(app.handle_agent_key(KeyCode::Char('i'), KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(app.agent_panel_view().unwrap().follow_up.unwrap().text, "y");
    assert_eq!(app.take_session_close(), None);
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
    // Leave the composer and clear the draft.
    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Char('i'), KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Backspace, KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));

    // A working session is not intercepted and keeps its normal confirmation
    // behaviour when marking done through the explicit dashboard action.
    app.active_run.as_mut().unwrap().state = AgentRunState::Running;
    assert!(app.handle_agent_key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(app.take_session_close(), None);
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
    assert_eq!(app.agent_confirmation(), None);
    let task = repo.get_task(task_id).unwrap();
    app.dispatch(Action::Navigate(Screen::ProjectDashboard {
        project_id: task.project_id,
    }));
    app.dispatch(Action::UpdateTaskStatus {
        task_id,
        new_status: Status::Done,
    });
    let question = app
        .agent_confirmation()
        .expect("a working turn still asks before cancelling");
    assert!(question.contains("cancels the turn"), "{question}");
    assert_eq!(app.take_session_close(), None);
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
}

#[test]
fn a_follow_up_hides_the_accept_hint_until_the_next_turn_finishes() {
    let (repo, mut app, task_id, session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));
    assert!(app.agent_panel_view().unwrap().awaiting_review);

    assert!(app.handle_agent_key(KeyCode::Char('i'), KeyModifiers::NONE));
    for character in "more".chars() {
        app.handle_agent_key(KeyCode::Char(character), KeyModifiers::NONE);
    }
    assert!(app.handle_agent_key(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.take_follow_up().is_some());
    assert_eq!(app.agent_run().unwrap().state, AgentRunState::Running);
    assert!(!app.agent_panel_view().unwrap().awaiting_review);

    // The loop calls mark_started before the follow-up turn starts.
    repo.update_task_status(task_id, Status::InProgress)
        .unwrap();
    app.agent_turn_started(&crate::tui::events::AgentTurnStarted {
        session: session.clone(),
        agent: "claude".to_string(),
        task_id,
        turn: 2,
    });
    assert!(!app.agent_panel_view().unwrap().awaiting_review);

    app.finish_agent_turn(&turn(
        task_id,
        &session,
        7,
        2,
        crate::tui::events::AgentRunOutcome::finished("end_turn"),
        false,
    ));
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
    assert_eq!(app.agent_run().unwrap().state, AgentRunState::WaitingReply);
    assert!(app.agent_panel_view().unwrap().awaiting_review);
}

#[test]
fn accepting_with_y_respects_incomplete_dependencies() {
    let (repo, mut app, task_id, session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));
    let task = repo.get_task(task_id).unwrap();
    let blocker = repo
        .create_task(
            task.project_id,
            task.version_id,
            "Blocker",
            "",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();
    repo.add_dependency(task_id, blocker).unwrap();

    assert!(app.agent_panel_view().unwrap().awaiting_review);
    assert!(app.handle_agent_key(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(app.take_session_close(), Some(session.clone()));
    app.agent_session_closed(&crate::tui::events::AgentSessionClosed {
        session,
        task_id,
        status: AgentRunStatus::Finished,
        summary: "closed".to_string(),
        turns: 2,
        finish_error: None,
    });

    assert!(app.agent_run().is_none(), "the session closed");
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
    assert_eq!(
        app.error(),
        Some("Cannot mark task as done: it has incomplete dependencies")
    );
    assert!(!app.agent_panel_view().unwrap().awaiting_review);
}

#[test]
fn closing_without_accepting_leaves_the_task_in_review_for_the_list() {
    let (repo, mut app, task_id, session, _clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));

    assert!(app.handle_agent_key(KeyCode::Char('d'), KeyModifiers::CONTROL));
    assert_eq!(app.take_session_close(), Some(session.clone()));
    app.agent_session_closed(&crate::tui::events::AgentSessionClosed {
        session,
        task_id,
        status: AgentRunStatus::Finished,
        summary: "closed".to_string(),
        turns: 1,
        finish_error: None,
    });

    assert!(app.agent_run().is_none());
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
    let task = repo.get_task(task_id).unwrap();
    app.dispatch(Action::Navigate(Screen::ProjectDashboard {
        project_id: task.project_id,
    }));
    app.dispatch(Action::UpdateTaskStatus {
        task_id,
        new_status: Status::Done,
    });
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::Done);
}

#[test]
fn an_idle_timeout_close_without_accepting_leaves_the_task_in_review() {
    let (repo, mut app, task_id, session, clock, _workspace) =
        waiting_app(std::time::Duration::from_secs(10));
    set_millis(&clock, 10_000);
    app.tick();
    assert_eq!(app.take_session_close(), Some(session.clone()));

    app.agent_session_closed(&crate::tui::events::AgentSessionClosed {
        session,
        task_id,
        status: AgentRunStatus::Finished,
        summary: "closed".to_string(),
        turns: 1,
        finish_error: None,
    });
    assert_eq!(repo.get_task(task_id).unwrap().status, Status::InReview);
}

#[test]
fn t_toggles_the_thinking_of_the_chat_and_resets_the_scroll() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    app.record_agent_event(AgentEvent {
        session: session.clone(),
        agent: "claude".to_string(),
        event: AcpEvent::Update(SessionUpdateNotification {
            session_id: session.clone(),
            update: SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text("Internal reasoning."),
                message_id: None,
            },
        }),
    });

    assert!(!app.agent_panel_view().unwrap().show_thinking);
    assert!(app.handle_agent_key(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.agent_panel_view().unwrap().scroll, 1);

    // t reveals the thinking and returns to the tail of the filtered text.
    assert!(app.handle_agent_key(KeyCode::Char('t'), KeyModifiers::NONE));
    let view = app.agent_panel_view().unwrap();
    assert!(view.show_thinking);
    assert_eq!(view.scroll, 0);

    // Keys consumed by the history overlay do not toggle the chat.
    assert!(app.handle_agent_key(KeyCode::Char('h'), KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Char('t'), KeyModifiers::NONE));
    assert!(app.agent_panel_view().unwrap().show_thinking);
    assert!(app.handle_agent_key(KeyCode::Esc, KeyModifiers::NONE));

    // Back in the chat, t hides it again.
    assert!(app.handle_agent_key(KeyCode::Char('t'), KeyModifiers::NONE));
    assert!(!app.agent_panel_view().unwrap().show_thinking);
}

#[test]
fn a_tool_call_closes_a_trailing_thought_without_hiding_it() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    app.record_agent_event(AgentEvent {
        session: session.clone(),
        agent: "claude".to_string(),
        event: AcpEvent::Update(SessionUpdateNotification {
            session_id: session.clone(),
            update: SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text("Internal reasoning."),
                message_id: None,
            },
        }),
    });
    let view = app.agent_panel_view().unwrap();
    assert_eq!(
        view.active.unwrap().messages.last().unwrap().kind,
        crate::tui::transcript::MessageKind::Thought
    );

    app.record_agent_event(AgentEvent {
        session: session.clone(),
        agent: "claude".to_string(),
        event: AcpEvent::Update(SessionUpdateNotification {
            session_id: session,
            update: SessionUpdate::ToolCall {
                tool_call_id: "call-1".to_string(),
                title: Some("Run cargo test".to_string()),
                kind: Some(ToolKind::from("execute")),
                status: Some(ToolCallStatus::from("in_progress")),
                content: Vec::new(),
                locations: Vec::new(),
                raw_input: None,
            },
        }),
    });
    let view = app.agent_panel_view().unwrap();
    let messages = view.active.unwrap().messages;
    assert!(
        messages
            .iter()
            .any(|message| message.kind == crate::tui::transcript::MessageKind::Thought),
        "{messages:?}"
    );
    assert_ne!(
        messages.last().unwrap().kind,
        crate::tui::transcript::MessageKind::Thought
    );
}

#[test]
fn initial_zero_usage_stays_hidden_until_a_real_report_arrives() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);

    // pi-acp announces the window size at session open with used = 0.
    app.record_agent_event(usage_event("sess-1", 0, 1_000_000));
    assert_eq!(app.agent_status().unwrap().usage, None);
    assert_eq!(app.agent_panel_view().unwrap().active.unwrap().usage, None);

    let expected = Usage {
        used: 318_300,
        size: 1_000_000,
        cost: None,
    };
    app.record_agent_event(usage_event("sess-1", 318_300, 1_000_000));
    assert_eq!(app.agent_status().unwrap().usage, Some(&expected));
    assert_eq!(
        app.agent_panel_view().unwrap().active.unwrap().usage,
        Some(&expected)
    );
}

#[test]
fn latest_usage_survives_turns_follow_ups_and_zero_reports() {
    let (repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    repo.update_task_status(task_id, Status::InProgress)
        .unwrap();

    let expected = Usage {
        used: 12_300,
        size: 200_000,
        cost: None,
    };
    app.record_agent_event(usage_event("sess-1", 12_300, 200_000));
    app.finish_agent_turn(&finished(task_id, &session, 7, "Done."));
    assert_eq!(app.agent_status().unwrap().usage, Some(&expected));
    assert_eq!(
        app.agent_panel_view().unwrap().active.unwrap().usage,
        Some(&expected)
    );

    // A follow-up starts a new turn without resetting the known usage.
    app.agent_turn_started(&crate::tui::events::AgentTurnStarted {
        session: session.clone(),
        agent: "claude".to_string(),
        task_id,
        turn: 2,
    });
    assert_eq!(app.agent_status().unwrap().usage, Some(&expected));

    // Another initial zero report does not clear the last real value.
    app.record_agent_event(usage_event("sess-1", 0, 1_000_000));
    assert_eq!(app.agent_status().unwrap().usage, Some(&expected));

    // Periodic in-turn reports are reflected as soon as they arrive.
    let updated = Usage {
        used: 54_321,
        size: 1_000_000,
        cost: None,
    };
    app.record_agent_event(usage_event("sess-1", 54_321, 1_000_000));
    assert_eq!(app.agent_status().unwrap().usage, Some(&updated));
    assert_eq!(
        app.agent_panel_view().unwrap().active.unwrap().usage,
        Some(&updated)
    );

    // And the last value is retained after the turn ends.
    app.finish_agent_turn(&turn(
        task_id,
        &session,
        7,
        2,
        crate::tui::events::AgentRunOutcome::finished("end_turn"),
        false,
    ));
    assert_eq!(app.agent_status().unwrap().usage, Some(&updated));
}

#[test]
fn usage_is_isolated_per_session_and_selected_run() {
    let (repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    let project_id = repo.list_projects().unwrap()[0].id.unwrap();
    let version_id = repo.default_version_id(project_id).unwrap();
    let other_task = repo
        .create_task(
            project_id,
            version_id,
            "Other task",
            "",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();
    let old_run = repo.begin_agent_run(task_id, "claude", "sess-old").unwrap();
    repo.finish_agent_run(
        old_run.id.unwrap(),
        AgentRunStatus::Finished,
        Some("end_turn"),
        "old",
        "old note",
    )
    .unwrap();

    app.dispatch(Action::ImplementTask { task_id });
    let live = SessionId::new("sess-live");
    app.agent_session_started(live.clone(), None);
    let expected = Usage {
        used: 12_300,
        size: 200_000,
        cost: None,
    };
    app.record_agent_event(usage_event("sess-live", 12_300, 200_000));

    // A report from another session is recorded separately and never leaks.
    app.record_agent_event(usage_event("sess-other", 99_000, 1_000_000));
    assert_eq!(app.agent_status().unwrap().usage, Some(&expected));
    assert_eq!(
        app.agent_panel_view().unwrap().active.unwrap().usage,
        Some(&expected)
    );
    assert_eq!(
        app.agent_activity()[&SessionId::new("sess-other")].usage,
        Some(Usage {
            used: 99_000,
            size: 1_000_000,
            cost: None,
        })
    );

    // Opening another task shows no live session or usage from task one.
    app.open_agent_panel(other_task);
    let view = app.agent_panel_view().unwrap();
    assert!(view.active.is_none());
    assert!(!view.show_live);

    // Selecting the saved run of task one leaves the live session behind.
    app.open_agent_panel(task_id);
    assert!(app.handle_agent_key(KeyCode::Char('h'), KeyModifiers::NONE));
    assert!(app.handle_agent_key(KeyCode::Enter, KeyModifiers::NONE));
    let view = app.agent_panel_view().unwrap();
    assert!(!view.show_live);
    assert_eq!(view.history[view.selected_run].session_id, "sess-old");
}

#[test]
fn usage_update_reaches_the_panel_view_and_status_strip() {
    let (_repo, mut app, task_id, _workspace) = ready_app(&[("claude", "unused")]);
    app.dispatch(Action::ImplementTask { task_id });
    let session = SessionId::new("sess-1");
    app.agent_session_started(session.clone(), None);
    let expected = Usage {
        used: 12_300,
        size: 200_000,
        cost: None,
    };
    app.record_agent_event(AgentEvent {
        session: session.clone(),
        agent: "claude".to_string(),
        event: AcpEvent::Update(SessionUpdateNotification {
            session_id: session,
            update: SessionUpdate::UsageUpdate {
                used: 12_300,
                size: 200_000,
                cost: None,
            },
        }),
    });

    assert_eq!(app.agent_status().unwrap().usage, Some(&expected));
    let view = app.agent_panel_view().unwrap();
    assert_eq!(view.active.unwrap().usage, Some(&expected));
}
