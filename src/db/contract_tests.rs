// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared behavioral contract for `Repository` implementations.
//!
//! Every implementation of the trait must satisfy these tests so that
//! callers can rely on uniform behavior regardless of the backend
//! (Liskov Substitution Principle). Add new behavioral guarantees here
//! whenever the trait contract grows.

use crate::db::repository::{
    DependencyCounts, Repository, RepositoryPolicy, SnapshotRepository, TaskFilter,
};
use crate::db::sqlite::SqliteRepository;
use crate::db::stub::StubRepository;
use crate::domain::agent_run::{AgentRunStatus, CleanupState, RunWorkspace};
use crate::domain::error::{AppError, ErrorCode};
use crate::domain::project::Project;
use crate::domain::task::{Priority, Status, Task};
use crate::domain::task_batch::{BatchDependency, TaskBatchItem};
use crate::domain::validation::{MAX_NAME_LEN, MAX_TEXT_LEN};
use crate::domain::version::VersionStatus;

fn sqlite_repo() -> (tempfile::TempDir, SqliteRepository) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("contract.db");
    let repo = SqliteRepository::open(&path).unwrap();
    (dir, repo)
}

/// Runs the same assertion against every `Repository` implementation.
/// The implementation name is included in failure messages so the
/// offending backend is identifiable.
fn for_each_repo(f: impl Fn(&str, &dyn Repository)) {
    let (_dir, sqlite) = sqlite_repo();
    f("SqliteRepository", &sqlite);
    f("StubRepository", &StubRepository::default());
}

fn create_task(repo: &dyn Repository) -> i64 {
    let project = repo.create_project("P", "", None).unwrap();
    repo.create_task(
        project.id.unwrap(),
        repo.default_version_id(project.id.unwrap()).unwrap(),
        "T",
        "",
        Status::Todo,
        Priority::Medium,
    )
    .unwrap()
    .id
    .unwrap()
}

#[test]
fn add_task_note_rejects_empty_content() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let result = repo.add_task_note(task_id, "");
        assert!(
            matches!(result, Err(AppError::Validation(_))),
            "{name}: expected Validation error for empty content, got {result:?}"
        );
    });
}

#[test]
fn add_task_note_rejects_whitespace_only_content() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let result = repo.add_task_note(task_id, "  \t\n  ");
        assert!(
            matches!(result, Err(AppError::Validation(_))),
            "{name}: expected Validation error for whitespace-only content, got {result:?}"
        );
    });
}

#[test]
fn add_task_note_accepts_valid_content() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let note = repo
            .add_task_note(task_id, "valid note")
            .unwrap_or_else(|e| panic!("{name}: valid content rejected: {e}"));
        assert_eq!(note.task_id, task_id, "{name}");
        assert_eq!(note.content, "valid note", "{name}");
        assert!(note.id.is_some(), "{name}");
    });
}

#[test]
fn create_project_rejects_oversized_name() {
    for_each_repo(|name, repo| {
        let long = "a".repeat(MAX_NAME_LEN + 1);
        let result = repo.create_project(&long, "", None);
        assert!(
            matches!(result, Err(AppError::Validation(_))),
            "{name}: expected Validation error for an oversized project name, got {result:?}"
        );
    });
}

#[test]
fn create_task_rejects_oversized_description() {
    for_each_repo(|name, repo| {
        let project = repo.create_project("P", "", None).unwrap();
        let project_id = project.id.unwrap();
        let version_id = repo.default_version_id(project_id).unwrap();
        let long = "a".repeat(MAX_TEXT_LEN + 1);
        let result = repo.create_task(
            project_id,
            version_id,
            "T",
            &long,
            Status::Todo,
            Priority::Medium,
        );
        assert!(
            matches!(result, Err(AppError::Validation(_))),
            "{name}: expected Validation error for an oversized task description, got {result:?}"
        );
    });
}

#[test]
fn add_task_note_rejects_oversized_content() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let long = "a".repeat(MAX_TEXT_LEN + 1);
        let result = repo.add_task_note(task_id, &long);
        assert!(
            matches!(result, Err(AppError::Validation(_))),
            "{name}: expected Validation error for an oversized note, got {result:?}"
        );
    });
}

#[test]
fn list_tasks_page_filters_in_storage_and_paginates() {
    for_each_repo(|name, repo| {
        let project = repo.create_project("P", "", None).unwrap();
        let project_id = project.id.unwrap();
        let version_id = repo.default_version_id(project_id).unwrap();
        for (task_name, status, priority) in [
            ("todo-low", Status::Todo, Priority::Low),
            ("todo-high", Status::Todo, Priority::High),
            ("done-low", Status::Done, Priority::Low),
            ("progress", Status::InProgress, Priority::Medium),
        ] {
            repo.create_task(project_id, version_id, task_name, "", status, priority)
                .unwrap();
        }

        let todo = TaskFilter {
            project_id,
            version_id: Some(version_id),
            status: Some(Status::Todo),
            priority: None,
            ..Default::default()
        };
        assert_eq!(repo.count_tasks(&todo).unwrap(), 2, "{name}");
        assert_eq!(
            repo.list_tasks_page(&todo, 10, 0).unwrap().len(),
            2,
            "{name}"
        );

        let high = TaskFilter {
            priority: Some(Priority::High),
            ..todo.clone()
        };
        assert_eq!(repo.count_tasks(&high).unwrap(), 1, "{name}");
        let page = repo.list_tasks_page(&high, 10, 0).unwrap();
        assert_eq!(page[0].name, "todo-high", "{name}");

        let second = repo.list_tasks_page(&todo, 1, 1).unwrap();
        assert_eq!(second.len(), 1, "{name}");

        let done = TaskFilter {
            status: Some(Status::Done),
            ..todo.clone()
        };
        assert_eq!(repo.count_tasks(&done).unwrap(), 1, "{name}");
        assert_eq!(
            repo.list_tasks_page(&done, 10, 1).unwrap().len(),
            0,
            "{name}"
        );
    });
}

#[test]
fn list_task_notes_orders_newest_first() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let first = repo.add_task_note(task_id, "first").unwrap();
        let second = repo.add_task_note(task_id, "second").unwrap();
        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 2, "{name}");
        assert_eq!(
            notes[0].id, second.id,
            "{name}: newest note must come first"
        );
        assert_eq!(notes[1].id, first.id, "{name}: oldest note must come last");
    });
}

#[test]
fn get_task_note_returns_the_stored_note() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let note = repo.add_task_note(task_id, "stored note").unwrap();
        let found = repo.get_task_note(note.id.unwrap()).unwrap();
        assert_eq!(found, note, "{name}");
    });
}

#[test]
fn get_task_note_unknown_id_returns_not_found() {
    for_each_repo(|name, repo| {
        let result = repo.get_task_note(999);
        assert!(
            matches!(result, Err(AppError::NotFound)),
            "{name}: expected NotFound for unknown note id, got {result:?}"
        );
    });
}

#[test]
fn delete_task_note_unknown_id_returns_not_found() {
    for_each_repo(|name, repo| {
        let result = repo.delete_task_note(999);
        assert!(
            matches!(result, Err(AppError::NotFound)),
            "{name}: expected NotFound for unknown note id, got {result:?}"
        );
    });
}

#[test]
fn delete_task_cascades_notes() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        repo.add_task_note(task_id, "cascade me").unwrap();
        repo.delete_task(task_id).unwrap();
        assert!(
            repo.list_task_notes(task_id).unwrap().is_empty(),
            "{name}: notes must be cascade-deleted with their task"
        );
    });
}

#[test]
fn create_version_round_trips_and_defaults_to_backlog() {
    for_each_repo(|name, repo| {
        let project = repo.create_project("P", "", None).unwrap();
        let pid = project.id.unwrap();
        let version = repo.create_version(pid, "v1.0.0", "first").unwrap();
        assert!(version.id.is_some(), "{name}");
        assert_eq!(version.name, "v1.0.0", "{name}");
        assert_eq!(version.description, "first", "{name}");
        assert_eq!(version.status, VersionStatus::Backlog, "{name}");
        assert_eq!(
            repo.get_version(version.id.unwrap()).unwrap(),
            version,
            "{name}"
        );
    });
}

#[test]
fn create_version_with_status_stores_the_status_in_a_single_write() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let version = repo
            .create_version_with_status(pid, "v1.0.0", "first", VersionStatus::Released)
            .unwrap();
        assert_eq!(version.status, VersionStatus::Released, "{name}");
        // The persisted version already carries the requested status: no
        // intermediate Backlog state was written.
        assert_eq!(
            repo.get_version(version.id.unwrap()).unwrap(),
            version,
            "{name}"
        );
    });
}

#[test]
fn create_version_rejects_empty_and_duplicate_names() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        assert!(
            matches!(
                repo.create_version(pid, "  ", ""),
                Err(AppError::Validation(_))
            ),
            "{name}: blank name"
        );
        repo.create_version(pid, "v1.0.0", "").unwrap();
        assert!(
            matches!(
                repo.create_version(pid, "v1.0.0", ""),
                Err(AppError::DuplicateName(_))
            ),
            "{name}: duplicate name"
        );
    });
}

#[test]
fn new_project_has_default_version() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let versions = repo.list_versions_by_project(pid).unwrap();
        assert_eq!(versions.len(), 1, "{name}");
        assert_eq!(versions[0].name, "v0", "{name}");
    });
}

#[test]
fn list_versions_orders_open_backlog_released_and_newest_first_within_each() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        // `v0` already exists as Backlog.
        let released = repo.create_version(pid, "v1.0.0", "").unwrap();
        repo.update_version(released.id.unwrap(), "v1.0.0", "", VersionStatus::Released)
            .unwrap();
        let open_old = repo.create_version(pid, "v1.1.0", "").unwrap();
        repo.update_version(open_old.id.unwrap(), "v1.1.0", "", VersionStatus::Open)
            .unwrap();
        repo.create_version(pid, "v1.2.0", "").unwrap();
        let open_new = repo.create_version(pid, "v1.3.0", "").unwrap();
        repo.update_version(open_new.id.unwrap(), "v1.3.0", "", VersionStatus::Open)
            .unwrap();

        let names: Vec<String> = repo
            .list_versions_by_project(pid)
            .unwrap()
            .into_iter()
            .map(|v| v.name)
            .collect();
        assert_eq!(
            names,
            vec!["v1.3.0", "v1.1.0", "v1.2.0", "v0", "v1.0.0"],
            "{name}"
        );
    });
}

#[test]
fn update_version_rejects_duplicate_name_and_missing_id() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let a = repo.create_version(pid, "v1.0.0", "").unwrap();
        repo.create_version(pid, "v1.1.0", "").unwrap();
        assert!(
            matches!(
                repo.update_version(a.id.unwrap(), "v1.1.0", "", VersionStatus::Open),
                Err(AppError::DuplicateName(_))
            ),
            "{name}: rename to existing"
        );
        assert!(
            matches!(
                repo.update_version(9_999, "x", "", VersionStatus::Open),
                Err(AppError::NotFound)
            ),
            "{name}: missing id"
        );
    });
}

#[test]
fn next_version_name_follows_highest_semver() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        assert_eq!(repo.next_version_name(pid).unwrap(), "v0.1.0", "{name}");
        repo.create_version(pid, "v0.1.0", "").unwrap();
        repo.create_version(pid, "v1.2.3", "").unwrap();
        assert_eq!(repo.next_version_name(pid).unwrap(), "v1.3.0", "{name}");
    });
}

#[test]
fn create_task_rejects_version_from_another_project() {
    for_each_repo(|name, repo| {
        let a = repo.create_project("A", "", None).unwrap().id.unwrap();
        let b = repo.create_project("B", "", None).unwrap().id.unwrap();
        let foreign = repo.default_version_id(b).unwrap();
        assert!(
            matches!(
                repo.create_task(a, foreign, "T", "", Status::Todo, Priority::Low),
                Err(AppError::Validation(_))
            ),
            "{name}"
        );
    });
}

#[test]
fn add_dependency_rejects_cross_version_tasks() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v1 = repo.default_version_id(pid).unwrap();
        let v2 = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = repo
            .create_task(pid, v1, "A", "", Status::Todo, Priority::Low)
            .unwrap()
            .id
            .unwrap();
        let b = repo
            .create_task(pid, v2, "B", "", Status::Todo, Priority::Low)
            .unwrap()
            .id
            .unwrap();
        assert!(
            matches!(repo.add_dependency(a, b), Err(AppError::Validation(_))),
            "{name}"
        );
    });
}

#[test]
fn dependency_counts_matches_individual_queries() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.default_version_id(pid).unwrap();
        let a = task_in_version(repo, pid, v, "A");
        let b = task_in_version(repo, pid, v, "B");
        let c = task_in_version(repo, pid, v, "C");
        let isolated = task_in_version(repo, pid, v, "Isolated");
        // B waits for A; C waits for A and B: one task has no edges at all.
        repo.add_dependency(b, a).unwrap();
        repo.add_dependency(c, a).unwrap();
        repo.add_dependency(c, b).unwrap();

        // Duplicates and unknown ids must not duplicate or invent entries.
        let ids = vec![a, b, c, isolated, a, 999_999];
        let counts = repo.dependency_counts(&ids).unwrap();
        for id in [a, b, c, isolated] {
            let expected = DependencyCounts {
                depends_on: repo.get_dependencies(id).unwrap().len() as u32,
                blocks: repo.get_dependents(id).unwrap().len() as u32,
            };
            assert_eq!(
                counts.get(&id).copied().unwrap_or_default(),
                expected,
                "{name}: task {id}"
            );
        }
        assert_eq!(
            counts.get(&a).copied().unwrap_or_default(),
            DependencyCounts {
                depends_on: 0,
                blocks: 2
            },
            "{name}: A"
        );
        assert_eq!(
            counts.get(&c).copied().unwrap_or_default(),
            DependencyCounts {
                depends_on: 2,
                blocks: 0
            },
            "{name}: C"
        );
        assert!(!counts.contains_key(&isolated), "{name}: isolated task");
        assert!(!counts.contains_key(&999_999), "{name}: unknown task");
        assert!(
            repo.dependency_counts(&[]).unwrap().is_empty(),
            "{name}: empty page"
        );
    });
}

#[test]
fn delete_project_removes_its_versions_tasks_notes_dependencies_and_summaries() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v1 = repo.default_version_id(pid).unwrap();
        let v2 = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let keep_pid = repo.create_project("Keep", "", None).unwrap().id.unwrap();
        let keep_v = repo.default_version_id(keep_pid).unwrap();

        let v1_task = task_in_version(repo, pid, v1, "V1");
        let a = task_in_version(repo, pid, v2, "A");
        let b = task_in_version(repo, pid, v2, "B");
        let keep = task_in_version(repo, keep_pid, keep_v, "Keep");
        repo.add_dependency(b, a).unwrap();
        let note = repo.add_task_note(a, "note").unwrap();
        repo.create_version_summary(v2, "Summary", "{}").unwrap();

        repo.delete_project(pid).unwrap();

        assert!(
            matches!(repo.get_project(pid), Err(AppError::NotFound)),
            "{name}: project"
        );
        assert!(
            matches!(repo.get_version(v1), Err(AppError::NotFound)),
            "{name}: v1"
        );
        assert!(
            matches!(repo.get_version(v2), Err(AppError::NotFound)),
            "{name}: v2"
        );
        assert!(
            matches!(repo.get_task(v1_task), Err(AppError::NotFound)),
            "{name}: v1 task"
        );
        assert!(
            matches!(repo.get_task(a), Err(AppError::NotFound)),
            "{name}: task a"
        );
        assert!(
            matches!(repo.get_task(b), Err(AppError::NotFound)),
            "{name}: task b"
        );
        assert!(
            matches!(
                repo.delete_task_note(note.id.unwrap()),
                Err(AppError::NotFound)
            ),
            "{name}: note"
        );
        assert!(repo.get_dependencies(b).unwrap().is_empty(), "{name}: deps");
        assert!(
            repo.list_version_summaries(v2).unwrap().is_empty(),
            "{name}: summaries"
        );

        // A different project must stay untouched.
        assert!(repo.get_project(keep_pid).is_ok(), "{name}: other project");
        assert!(repo.get_task(keep).is_ok(), "{name}: other task");
    });
}

#[test]
fn delete_version_removes_its_tasks_and_dependencies() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v1 = repo.default_version_id(pid).unwrap();
        let v2 = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let keep = repo
            .create_task(pid, v1, "Keep", "", Status::Todo, Priority::Low)
            .unwrap()
            .id
            .unwrap();
        let gone = repo
            .create_task(pid, v2, "Gone", "", Status::Todo, Priority::Low)
            .unwrap()
            .id
            .unwrap();
        let gone2 = repo
            .create_task(pid, v2, "Gone2", "", Status::Todo, Priority::Low)
            .unwrap()
            .id
            .unwrap();
        repo.add_dependency(gone, gone2).unwrap();
        repo.delete_version(v2).unwrap();
        assert!(repo.get_version(v2).is_err(), "{name}");
        assert!(
            matches!(repo.get_task(gone), Err(AppError::NotFound)),
            "{name}"
        );
        assert!(repo.get_dependencies(gone).unwrap().is_empty(), "{name}");
        let remaining: Vec<i64> = repo
            .list_tasks_by_project(pid)
            .unwrap()
            .into_iter()
            .filter_map(|t| t.id)
            .collect();
        assert_eq!(remaining, vec![keep], "{name}");
    });
}

fn task_in_version(repo: &dyn Repository, pid: i64, version: i64, name: &str) -> i64 {
    repo.create_task(pid, version, name, "", Status::Todo, Priority::Low)
        .unwrap()
        .id
        .unwrap()
}

#[test]
fn ids_are_scoped_per_table_like_sqlite_rowids() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let vid = repo.default_version_id(pid).unwrap();
        let tid = task_in_version(repo, pid, vid, "T");
        let note = repo.add_task_note(tid, "n").unwrap();

        assert_eq!(pid, 1, "{name}: first project id");
        assert_eq!(vid, 1, "{name}: first version id");
        assert_eq!(tid, 1, "{name}: first task id");
        assert_eq!(note.id, Some(1), "{name}: first note id");
    });
}

#[test]
fn set_dependencies_replaces_full_set_and_clears_on_empty() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.default_version_id(pid).unwrap();
        let a = task_in_version(repo, pid, v, "A");
        let b = task_in_version(repo, pid, v, "B");
        let c = task_in_version(repo, pid, v, "C");
        repo.add_dependency(a, b).unwrap();

        repo.set_dependencies(a, &[c, c]).expect(name);
        assert_eq!(repo.get_dependencies(a).unwrap(), vec![c], "{name}");

        repo.set_dependencies(a, &[]).expect(name);
        assert!(repo.get_dependencies(a).unwrap().is_empty(), "{name}");
    });
}

#[test]
fn set_dependencies_rejects_invalid_sets_without_changing_anything() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v1 = repo.default_version_id(pid).unwrap();
        let v2 = repo.create_version(pid, "v2", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v1, "A");
        let b = task_in_version(repo, pid, v1, "B");
        let other = task_in_version(repo, pid, v2, "Other");
        repo.add_dependency(a, b).unwrap();

        // self-dependency
        assert!(
            matches!(
                repo.set_dependencies(a, &[b, a]),
                Err(AppError::DependencyCycle)
            ),
            "{name}: self"
        );
        // cross-version
        assert!(
            matches!(
                repo.set_dependencies(a, &[other]),
                Err(AppError::Validation(_))
            ),
            "{name}: cross-version"
        );
        // cycle: b depends on a while a depends on b
        assert!(
            matches!(
                repo.set_dependencies(b, &[a]),
                Err(AppError::DependencyCycle)
            ),
            "{name}: cycle"
        );
        // unknown dependency id
        assert!(
            matches!(
                repo.set_dependencies(a, &[999_999]),
                Err(AppError::NotFound)
            ),
            "{name}: unknown"
        );
        // unknown task
        assert!(
            matches!(
                repo.set_dependencies(999_999, &[a]),
                Err(AppError::NotFound)
            ),
            "{name}: unknown task"
        );
        assert_eq!(repo.get_dependencies(a).unwrap(), vec![b], "{name}");
    });
}

#[test]
fn set_dependencies_detects_cycles_inside_the_new_set() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.default_version_id(pid).unwrap();
        let a = task_in_version(repo, pid, v, "A");
        let b = task_in_version(repo, pid, v, "B");
        let c = task_in_version(repo, pid, v, "C");
        // c -> b already exists; setting b -> c would close a cycle with the new set.
        repo.add_dependency(c, b).unwrap();
        assert!(
            matches!(
                repo.set_dependencies(b, &[a, c]),
                Err(AppError::DependencyCycle)
            ),
            "{name}"
        );
        assert!(repo.get_dependencies(b).unwrap().is_empty(), "{name}");
    });
}

#[test]
fn update_task_priority_changes_only_priority() {
    for_each_repo(|name, repo| {
        let id = create_task(repo);
        let before = repo.get_task(id).unwrap();
        let updated = repo.update_task_priority(id, Priority::High).expect(name);
        assert_eq!(updated.priority, Priority::High, "{name}");
        assert_eq!(updated.name, before.name, "{name}");
        assert_eq!(updated.status, before.status, "{name}");
        assert_eq!(updated.description, before.description, "{name}");
        assert_eq!(
            repo.get_task(id).unwrap().priority,
            Priority::High,
            "{name}"
        );
    });
}

#[test]
fn update_task_priority_unknown_id_returns_not_found() {
    for_each_repo(|name, repo| {
        let err = repo
            .update_task_priority(999_999, Priority::Low)
            .unwrap_err();
        assert!(matches!(err, AppError::NotFound), "{name}: {err:?}");
    });
}

#[test]
fn list_tasks_by_version_only_returns_that_version() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v1 = repo.default_version_id(pid).unwrap();
        let v2 = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        repo.create_task(pid, v1, "A", "", Status::Todo, Priority::Low)
            .unwrap();
        repo.create_task(pid, v2, "B", "", Status::Todo, Priority::Low)
            .unwrap();
        let tasks = repo.list_tasks_by_version(v2).unwrap();
        assert_eq!(tasks.len(), 1, "{name}");
        assert_eq!(tasks[0].name, "B", "{name}");
        assert_eq!(repo.list_tasks_by_project(pid).unwrap().len(), 2, "{name}");
    });
}

#[test]
fn move_task_reassigns_only_version_id() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v1 = repo.default_version_id(pid).unwrap();
        let v2 = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let id = repo
            .create_task(pid, v1, "A", "desc", Status::InProgress, Priority::High)
            .unwrap()
            .id
            .unwrap();
        let before = repo.get_task(id).unwrap();

        let moved = repo.move_task(id, v2).expect(name);
        assert_eq!(moved.version_id, v2, "{name}");
        assert_eq!(moved.name, before.name, "{name}");
        assert_eq!(moved.description, before.description, "{name}");
        assert_eq!(moved.status, before.status, "{name}");
        assert_eq!(moved.priority, before.priority, "{name}");
        assert_eq!(moved.created_at, before.created_at, "{name}");
        assert_eq!(repo.get_task(id).unwrap().version_id, v2, "{name}");
        assert!(repo.list_tasks_by_version(v1).unwrap().is_empty(), "{name}");
        assert_eq!(repo.list_tasks_by_version(v2).unwrap().len(), 1, "{name}");
    });
}

#[test]
fn move_task_keeps_notes() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v1 = repo.default_version_id(pid).unwrap();
        let v2 = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let id = repo
            .create_task(pid, v1, "A", "", Status::Todo, Priority::Low)
            .unwrap()
            .id
            .unwrap();
        repo.add_task_note(id, "progress").unwrap();
        repo.move_task(id, v2).expect(name);
        let notes = repo.list_task_notes(id).unwrap();
        assert_eq!(notes.len(), 1, "{name}");
        assert_eq!(notes[0].content, "progress", "{name}");
    });
}

#[test]
fn move_task_rejects_version_from_another_project() {
    for_each_repo(|name, repo| {
        let p1 = repo.create_project("P1", "", None).unwrap().id.unwrap();
        let p2 = repo.create_project("P2", "", None).unwrap().id.unwrap();
        let v1 = repo.default_version_id(p1).unwrap();
        let foreign = repo.default_version_id(p2).unwrap();
        let id = repo
            .create_task(p1, v1, "A", "", Status::Todo, Priority::Low)
            .unwrap()
            .id
            .unwrap();
        let err = repo.move_task(id, foreign).unwrap_err();
        assert!(matches!(err, AppError::Validation(_)), "{name}: {err:?}");
        assert_eq!(repo.get_task(id).unwrap().version_id, v1, "{name}");
    });
}

#[test]
fn move_task_rejects_tasks_with_dependencies_or_dependents() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v1 = repo.default_version_id(pid).unwrap();
        let v2 = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v1, "A");
        let b = task_in_version(repo, pid, v1, "B");
        repo.add_dependency(b, a).unwrap();

        // b depends on a: both are blocked from moving.
        let err = repo.move_task(b, v2).unwrap_err();
        assert!(
            matches!(err, AppError::InvalidTransition(_)),
            "{name}: {err:?}"
        );
        let err = repo.move_task(a, v2).unwrap_err();
        assert!(
            matches!(err, AppError::InvalidTransition(_)),
            "{name}: {err:?}"
        );
        assert_eq!(repo.get_task(a).unwrap().version_id, v1, "{name}");
        assert_eq!(repo.get_task(b).unwrap().version_id, v1, "{name}");
        assert_eq!(repo.get_dependencies(b).unwrap(), vec![a], "{name}");

        // Once the edge is removed, the move succeeds.
        repo.remove_dependency(b, a).unwrap();
        repo.move_task(a, v2).expect(name);
    });
}

#[test]
fn move_task_to_current_version_is_noop() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v1 = repo.default_version_id(pid).unwrap();
        let a = task_in_version(repo, pid, v1, "A");
        let b = task_in_version(repo, pid, v1, "B");
        repo.add_dependency(b, a).unwrap();
        // No-op even with dependencies: nothing is written.
        let same = repo.move_task(b, v1).expect(name);
        assert_eq!(same.version_id, v1, "{name}");
        assert_eq!(repo.get_dependencies(b).unwrap(), vec![a], "{name}");
    });
}

#[test]
fn move_task_unknown_task_or_version_returns_not_found() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v1 = repo.default_version_id(pid).unwrap();
        let id = task_in_version(repo, pid, v1, "A");
        let err = repo.move_task(999_999, v1).unwrap_err();
        assert!(matches!(err, AppError::NotFound), "{name}: task {err:?}");
        let err = repo.move_task(id, 999_999).unwrap_err();
        assert!(matches!(err, AppError::NotFound), "{name}: version {err:?}");
    });
}

#[test]
fn can_compact_rejects_non_done_tasks() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v, "A");
        assert!(
            matches!(repo.can_compact(v), Err(AppError::Validation(_))),
            "{name}: todo task must block compaction"
        );
        repo.update_task_status(a, Status::Done).unwrap();
        assert!(repo.can_compact(v).is_ok(), "{name}");
    });
}

#[test]
fn can_compact_rejects_empty_version_without_previous_summary() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        assert!(
            matches!(repo.can_compact(v), Err(AppError::Validation(_))),
            "{name}"
        );
    });
}

#[test]
fn can_compact_accepts_empty_version_with_previous_summary() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v, "A");
        repo.update_task_status(a, Status::Done).unwrap();
        let snapshot = repo.build_compact_snapshot(v).unwrap();
        repo.create_version_summary(v, "First", &snapshot).unwrap();
        repo.delete_done_tasks_by_version(v).unwrap();
        assert!(repo.can_compact(v).is_ok(), "{name}");
    });
}

#[test]
fn build_compact_snapshot_omits_previous_summary_on_first_compaction() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v, "A");
        repo.update_task_status(a, Status::Done).unwrap();
        let snapshot = repo.build_compact_snapshot(v).unwrap();
        let json: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
        assert!(json["previous_summary"].is_null(), "{name}");
        assert_eq!(json["tasks"].as_array().unwrap().len(), 1, "{name}");
    });
}

#[test]
fn build_compact_snapshot_includes_previous_summary_recursively() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v, "A");
        repo.update_task_status(a, Status::Done).unwrap();

        let first = repo.build_compact_snapshot(v).unwrap();
        repo.create_version_summary(v, "First", &first).unwrap();

        let second = repo.build_compact_snapshot(v).unwrap();
        let second_json: serde_json::Value = serde_json::from_str(&second).unwrap();
        let prev = &second_json["previous_summary"];
        assert!(!prev.is_null(), "{name}: previous_summary must be present");
        assert_eq!(prev["summary"], "First", "{name}");

        let prev_snapshot: serde_json::Value =
            serde_json::from_str(prev["snapshot_json"].as_str().unwrap()).unwrap();
        let first_json: serde_json::Value = serde_json::from_str(&first).unwrap();
        assert_eq!(prev_snapshot, first_json, "{name}");
    });
}

#[test]
fn delete_done_tasks_by_version_cascades_notes_and_dependencies() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let keep_v = repo.default_version_id(pid).unwrap();
        let keep = task_in_version(repo, pid, keep_v, "Keep");
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v, "A");
        let b = task_in_version(repo, pid, v, "B");
        // b (todo) depends on a (done): the edge must disappear with a.
        repo.add_dependency(b, a).unwrap();
        repo.add_task_note(a, "note A").unwrap();
        repo.update_task_status(a, Status::Done).unwrap();

        repo.delete_done_tasks_by_version(v).unwrap();

        assert!(
            matches!(repo.get_task(a), Err(AppError::NotFound)),
            "{name}"
        );
        assert!(repo.get_dependencies(b).unwrap().is_empty(), "{name}");
        assert!(repo.list_task_notes(a).unwrap().is_empty(), "{name}");
        assert!(repo.get_task(keep).is_ok(), "{name}");
    });
}

#[test]
fn delete_done_tasks_by_version_keeps_todo_tasks_intact() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let done = task_in_version(repo, pid, v, "Done");
        let todo = task_in_version(repo, pid, v, "Todo");
        repo.add_task_note(todo, "keep me").unwrap();
        repo.update_task_status(done, Status::Done).unwrap();

        repo.delete_done_tasks_by_version(v).unwrap();

        assert!(
            matches!(repo.get_task(done), Err(AppError::NotFound)),
            "{name}"
        );
        let remaining = repo.get_task(todo).unwrap();
        assert_eq!(remaining.status, Status::Todo, "{name}");
        assert_eq!(repo.list_task_notes(todo).unwrap().len(), 1, "{name}");
        assert_eq!(repo.list_tasks_by_version(v).unwrap().len(), 1, "{name}");
    });
}

#[test]
fn can_compact_rejects_in_progress_tasks() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let done = task_in_version(repo, pid, v, "Done");
        let wip = task_in_version(repo, pid, v, "WIP");
        repo.update_task_status(done, Status::Done).unwrap();
        repo.update_task_status(wip, Status::InProgress).unwrap();
        assert!(
            matches!(repo.can_compact(v), Err(AppError::Validation(_))),
            "{name}: in_progress must block compaction"
        );
    });
}

#[test]
fn can_compact_rejects_in_review_tasks() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let done = task_in_version(repo, pid, v, "Done");
        let review = task_in_version(repo, pid, v, "Review");
        repo.update_task_status(done, Status::Done).unwrap();
        repo.update_task_status(review, Status::InReview).unwrap();
        assert!(
            matches!(repo.can_compact(v), Err(AppError::Validation(_))),
            "{name}: in_review must block compaction"
        );
    });
}

#[test]
fn in_review_is_not_ready_claimable_or_done_for_dependencies() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.default_version_id(pid).unwrap();
        let blocker = task_in_version(repo, pid, v, "Blocker");
        let dependent = task_in_version(repo, pid, v, "Dependent");
        repo.add_dependency(dependent, blocker).unwrap();
        repo.update_task_status(blocker, Status::InReview).unwrap();

        assert!(
            repo.list_ready_tasks(pid, Some(v)).unwrap().is_empty(),
            "{name}: an in_review blocker is not done and itself is not todo"
        );
        assert!(
            matches!(
                repo.claim_next_ready_task(pid, Some(v), None),
                Err(AppError::NoReadyTask(_))
            ),
            "{name}: in_review cannot be claimed"
        );
        assert!(
            matches!(
                repo.update_task_status(dependent, Status::Done),
                Err(AppError::DependencyBlocked { .. })
            ),
            "{name}: in_review does not satisfy a dependency"
        );
        assert_eq!(
            repo.get_task(blocker).unwrap().status,
            Status::InReview,
            "{name}"
        );
    });
}

#[test]
fn can_compact_rejects_only_todo_without_previous_summary() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        task_in_version(repo, pid, v, "A");
        task_in_version(repo, pid, v, "B");
        assert!(
            matches!(repo.can_compact(v), Err(AppError::Validation(_))),
            "{name}"
        );
    });
}

#[test]
fn can_compact_accepts_mix_of_done_and_todo() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let done = task_in_version(repo, pid, v, "Done");
        task_in_version(repo, pid, v, "Todo");
        repo.update_task_status(done, Status::Done).unwrap();
        assert!(repo.can_compact(v).is_ok(), "{name}");
    });
}

#[test]
fn build_compact_snapshot_contains_only_done_tasks_with_their_notes_and_deps() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v, "A");
        let b = task_in_version(repo, pid, v, "B");
        let todo = task_in_version(repo, pid, v, "Todo");
        repo.add_dependency(b, a).unwrap();
        repo.add_dependency(todo, b).unwrap();
        repo.add_task_note(a, "note A").unwrap();
        repo.add_task_note(todo, "note todo").unwrap();
        repo.update_task_status(a, Status::Done).unwrap();
        repo.update_task_status(b, Status::Done).unwrap();

        let snapshot = repo.build_compact_snapshot(v).unwrap();
        let json: serde_json::Value = serde_json::from_str(&snapshot).unwrap();
        let tasks = json["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 2, "{name}");
        assert!(tasks.iter().all(|t| t["status"] == "done"), "{name}");
        let notes = json["notes"].as_array().unwrap();
        assert_eq!(notes.len(), 1, "{name}");
        assert_eq!(notes[0]["task_id"], a, "{name}");
        let deps = json["dependencies"].as_array().unwrap();
        assert_eq!(deps.len(), 1, "{name}");
        assert_eq!(deps[0]["task_id"], b, "{name}");
        assert_eq!(deps[0]["depends_on_id"], a, "{name}");
    });
}

#[test]
fn create_version_summary_rejects_duplicate_for_same_version() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v, "A");
        repo.update_task_status(a, Status::Done).unwrap();
        let snapshot = repo.build_compact_snapshot(v).unwrap();
        repo.create_version_summary(v, "First", &snapshot).unwrap();
        assert!(
            matches!(
                repo.create_version_summary(v, "Second", &snapshot),
                Err(AppError::DuplicateName(_))
            ),
            "{name}"
        );
    });
}

#[test]
fn delete_version_summary_allows_recreate() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v, "A");
        repo.update_task_status(a, Status::Done).unwrap();
        let snapshot = repo.build_compact_snapshot(v).unwrap();
        let summary = repo.create_version_summary(v, "First", &snapshot).unwrap();
        let id = summary.id.unwrap();

        repo.delete_version_summary(id).unwrap();
        assert!(
            matches!(repo.get_version_summary(id), Err(AppError::NotFound)),
            "{name}"
        );

        let recreated = repo.create_version_summary(v, "Second", &snapshot).unwrap();
        assert_eq!(recreated.summary, "Second", "{name}");
    });
}

#[test]
fn compact_flow_preserves_unique_invariant() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v, "A");
        repo.update_task_status(a, Status::Done).unwrap();

        let snapshot = repo.build_compact_snapshot(v).unwrap();
        repo.delete_done_tasks_by_version(v).unwrap();
        repo.create_version_summary(v, "Summary", &snapshot)
            .unwrap();

        let summaries = repo.list_version_summaries(v).unwrap();
        assert_eq!(summaries.len(), 1, "{name}");
        assert_eq!(summaries[0].summary, "Summary", "{name}");
        assert_eq!(summaries[0].snapshot_json, snapshot, "{name}");
    });
}

#[test]
fn update_task_status_sets_and_clears_completed_at() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let task = repo.get_task(task_id).unwrap();
        assert_eq!(task.completed_at, None, "{name}");

        let done = repo.update_task_status(task_id, Status::Done).unwrap();
        assert_eq!(done.status, Status::Done, "{name}");
        assert!(done.completed_at.is_some(), "{name}");

        let reopened = repo.update_task_status(task_id, Status::Todo).unwrap();
        assert_eq!(reopened.status, Status::Todo, "{name}");
        assert_eq!(reopened.completed_at, None, "{name}");
    });
}

#[test]
fn update_task_sets_and_clears_completed_at() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        assert_eq!(repo.get_task(task_id).unwrap().completed_at, None, "{name}");

        let done = repo
            .update_task(task_id, "T", "", Status::Done, Priority::Medium)
            .unwrap();
        assert_eq!(done.status, Status::Done, "{name}");
        let completed_at = done
            .completed_at
            .clone()
            .unwrap_or_else(|| panic!("{name}: update_task did not set completed_at"));

        // Saving the task again while it stays done keeps the original date.
        let again = repo
            .update_task(task_id, "T2", "", Status::Done, Priority::Medium)
            .unwrap();
        assert_eq!(
            again.completed_at.as_deref(),
            Some(completed_at.as_str()),
            "{name}: completion date changed on a done task"
        );

        let reopened = repo
            .update_task(task_id, "T2", "", Status::Todo, Priority::Medium)
            .unwrap();
        assert_eq!(reopened.status, Status::Todo, "{name}");
        assert_eq!(reopened.completed_at, None, "{name}");
    });
}

#[test]
fn compact_version_replaces_summary_and_removes_only_done_tasks() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v, "A");
        let b = task_in_version(repo, pid, v, "B");
        repo.update_task_status(a, Status::Done).unwrap();

        let snapshot = repo.build_compact_snapshot(v).unwrap();
        repo.compact_version(v, "First", &snapshot).unwrap();
        assert!(
            matches!(repo.get_task(a), Err(AppError::NotFound)),
            "{name}"
        );
        assert!(repo.get_task(b).is_ok(), "todo task must stay: {name}");

        repo.update_task_status(b, Status::Done).unwrap();
        let snapshot = repo.build_compact_snapshot(v).unwrap();
        repo.compact_version(v, "Second", &snapshot).unwrap();
        let summaries = repo.list_version_summaries(v).unwrap();
        assert_eq!(summaries.len(), 1, "{name}");
        assert_eq!(summaries[0].summary, "Second", "{name}");
    });
}

#[test]
fn compact_version_on_unknown_version_changes_nothing() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = task_in_version(repo, pid, v, "A");
        repo.update_task_status(a, Status::Done).unwrap();

        assert!(repo.compact_version(9999, "X", "{}").is_err(), "{name}");
        assert!(repo.get_task(a).is_ok(), "done task must survive: {name}");
        assert!(repo.list_version_summaries(v).unwrap().is_empty(), "{name}");
    });
}

fn two_tasks(repo: &dyn Repository) -> (i64, i64) {
    let project = repo.create_project("P", "", None).unwrap();
    let pid = project.id.unwrap();
    let vid = repo.default_version_id(pid).unwrap();
    let create = |name: &str| {
        repo.create_task(pid, vid, name, "", Status::Todo, Priority::Medium)
            .unwrap()
            .id
            .unwrap()
    };
    (create("A"), create("B"))
}

#[test]
fn done_is_rejected_while_a_dependency_is_incomplete() {
    for_each_repo(|name, repo| {
        let (a, b) = two_tasks(repo);
        repo.add_dependency(a, b).unwrap();

        match repo.update_task_status(a, Status::Done) {
            Err(error @ AppError::DependencyBlocked { .. }) => {
                assert!(
                    error.to_string().contains("incomplete dependencies"),
                    "{name}"
                );
                assert_eq!(
                    error.blockers(),
                    [b],
                    "{name}: blockers travel with the error"
                );
                assert_eq!(
                    error.code(),
                    crate::domain::error::ErrorCode::DependencyBlocked
                );
            }
            other => panic!("{name}: expected dependency blocked, got {other:?}"),
        }
        assert_eq!(repo.get_task(a).unwrap().status, Status::Todo, "{name}");

        let edit = repo.update_task(a, "A", "", Status::Done, Priority::Medium);
        assert!(
            matches!(edit, Err(AppError::DependencyBlocked { .. })),
            "{name}"
        );
        assert_eq!(repo.get_task(a).unwrap().status, Status::Todo, "{name}");
    });
}

#[test]
fn done_is_allowed_once_dependencies_are_done() {
    for_each_repo(|name, repo| {
        let (a, b) = two_tasks(repo);
        repo.add_dependency(a, b).unwrap();
        repo.update_task_status(b, Status::Done).unwrap();
        assert_eq!(
            repo.update_task_status(a, Status::Done).unwrap().status,
            Status::Done,
            "{name}"
        );
    });
}

#[test]
fn done_to_done_is_a_noop_even_with_incomplete_dependencies() {
    for_each_repo(|name, repo| {
        let (a, b) = two_tasks(repo);
        // A is finished first; a blocker is added afterwards.
        repo.update_task_status(a, Status::Done).unwrap();
        repo.add_dependency(a, b).unwrap();

        assert_eq!(
            repo.update_task_status(a, Status::Done).unwrap().status,
            Status::Done,
            "{name}"
        );
        let edit = repo.update_task(a, "A", "", Status::Done, Priority::Medium);
        assert!(edit.is_ok(), "{name}: {edit:?}");
    });
}

#[test]
fn list_ready_tasks_excludes_blocked_and_non_todo_tasks() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let vid = repo.default_version_id(pid).unwrap();
        let add = |task_name: &str, status: Status, priority: Priority| {
            repo.create_task(pid, vid, task_name, "", status, priority)
                .unwrap()
                .id
                .unwrap()
        };
        add("low", Status::Todo, Priority::Low);
        add("high", Status::Todo, Priority::High);
        add("progress", Status::InProgress, Priority::High);
        let blocked = add("blocked", Status::Todo, Priority::High);
        let blocker = add("blocker", Status::Todo, Priority::Low);
        repo.add_dependency(blocked, blocker).unwrap();

        let names = |repo: &dyn Repository| -> Vec<String> {
            repo.list_ready_tasks(pid, Some(vid))
                .unwrap()
                .into_iter()
                .map(|t| t.name)
                .collect()
        };
        // Highest priority first, then lowest id; blocked and in-progress tasks are out.
        assert_eq!(names(repo), vec!["high", "low", "blocker"], "{name}");

        repo.update_task_status(blocker, Status::Done).unwrap();
        assert_eq!(names(repo), vec!["high", "blocked", "low"], "{name}");
    });
}

#[test]
fn list_ready_tasks_is_scoped_to_the_project() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let other = repo.create_project("Q", "", None).unwrap().id.unwrap();
        repo.create_task(
            other,
            repo.default_version_id(other).unwrap(),
            "elsewhere",
            "",
            Status::Todo,
            Priority::High,
        )
        .unwrap();
        assert!(
            repo.list_ready_tasks(pid, None).unwrap().is_empty(),
            "{name}"
        );
    });
}

#[test]
fn claim_next_ready_task_takes_the_top_task_and_records_the_note() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let vid = repo.default_version_id(pid).unwrap();
        repo.create_task(pid, vid, "low", "", Status::Todo, Priority::Low)
            .unwrap();
        repo.create_task(pid, vid, "high", "", Status::Todo, Priority::High)
            .unwrap();

        let claimed = repo
            .claim_next_ready_task(pid, Some(vid), Some("starting"))
            .unwrap();
        assert_eq!(claimed.name, "high", "{name}");
        assert_eq!(claimed.status, Status::InProgress, "{name}");
        assert_eq!(claimed.completed_at, None, "{name}");
        let notes = repo.list_task_notes(claimed.id.unwrap()).unwrap();
        assert_eq!(notes.len(), 1, "{name}");
        assert_eq!(notes[0].content, "starting", "{name}");

        let second = repo.claim_next_ready_task(pid, Some(vid), None).unwrap();
        assert_eq!(second.name, "low", "{name}");
        assert_ne!(second.id, claimed.id, "{name}");
    });
}

#[test]
fn claim_next_ready_task_without_ready_tasks_changes_nothing() {
    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let vid = repo.default_version_id(pid).unwrap();
        let blocked = repo
            .create_task(pid, vid, "blocked", "", Status::Todo, Priority::High)
            .unwrap()
            .id
            .unwrap();
        let blocker = repo
            .create_task(pid, vid, "blocker", "", Status::Todo, Priority::Low)
            .unwrap()
            .id
            .unwrap();
        repo.add_dependency(blocked, blocker).unwrap();
        repo.update_task_status(blocker, Status::InProgress)
            .unwrap();

        // The only todo task is blocked: nothing may be claimed.
        let result = repo.claim_next_ready_task(pid, None, Some("note"));
        assert!(
            matches!(result, Err(AppError::NoReadyTask(_))),
            "{name}: {result:?}"
        );
        assert_eq!(
            repo.get_task(blocked).unwrap().status,
            Status::Todo,
            "{name}"
        );
        assert!(repo.list_task_notes(blocked).unwrap().is_empty(), "{name}");
    });
}

#[test]
fn task_filters_narrow_the_listing_the_same_way_everywhere() {
    use crate::db::repository::Readiness;

    for_each_repo(|name, repo| {
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let vid = repo.default_version_id(pid).unwrap();
        let add = |task_name: &str, description: &str, status: Status, priority: Priority| {
            repo.create_task(pid, vid, task_name, description, status, priority)
                .unwrap()
                .id
                .unwrap()
        };
        let design = add(
            "Diseño de la API",
            "Revisar ÉCRAN",
            Status::Todo,
            Priority::High,
        );
        let plain = add("Plain", "nothing here", Status::Todo, Priority::Low);
        let blocked = add("Blocked", "", Status::Todo, Priority::Medium);
        let blocker = add("Blocker", "", Status::Todo, Priority::Medium);
        repo.add_dependency(blocked, blocker).unwrap();
        repo.add_task_note(plain, "nota con Ünïcode").unwrap();

        let ids = |filter: &TaskFilter| -> Vec<i64> {
            let mut found: Vec<i64> = repo
                .list_tasks_page(filter, 100, 0)
                .unwrap()
                .into_iter()
                .map(|t| t.id.unwrap())
                .collect();
            found.sort_unstable();
            found
        };
        let with = |change: TaskFilter| TaskFilter {
            project_id: pid,
            ..change
        };

        // Text folds letters beyond ASCII and searches name, description and notes.
        let text = |q: &str| {
            with(TaskFilter {
                text: Some(q.to_string()),
                ..Default::default()
            })
        };
        assert_eq!(ids(&text("diseño")), vec![design], "{name}");
        assert_eq!(
            ids(&text("écran")),
            vec![design],
            "{name}: description, folded"
        );
        assert_eq!(ids(&text("ÜNÏCODE")), vec![plain], "{name}: note, folded");
        assert!(ids(&text("zzz")).is_empty(), "{name}");
        assert!(
            ids(&text("%")).is_empty(),
            "{name}: wildcards are plain text"
        );

        // Ids, including the empty list which matches nothing.
        let by_ids = with(TaskFilter {
            ids: Some(vec![plain, blocker]),
            ..Default::default()
        });
        assert_eq!(
            ids(&by_ids),
            vec![plain.min(blocker), plain.max(blocker)],
            "{name}"
        );
        let none = with(TaskFilter {
            ids: Some(vec![]),
            ..Default::default()
        });
        assert!(ids(&none).is_empty(), "{name}");

        // Readiness: the blocked task waits for its blocker.
        let ready = with(TaskFilter {
            readiness: Some(Readiness::Ready),
            ..Default::default()
        });
        let mut expected_ready = vec![design, plain, blocker];
        expected_ready.sort_unstable();
        assert_eq!(ids(&ready), expected_ready, "{name}");
        let blocked_only = with(TaskFilter {
            readiness: Some(Readiness::Blocked),
            ..Default::default()
        });
        assert_eq!(ids(&blocked_only), vec![blocked], "{name}");
        repo.update_task_status(blocker, Status::Done).unwrap();
        assert!(
            ids(&blocked_only).is_empty(),
            "{name}: unblocked once the blocker is done"
        );

        // Time bound: every task was created now, so the past includes them all
        // and the far future excludes them all.
        let since = |bound: &str| {
            with(TaskFilter {
                touched_since: Some(bound.to_string()),
                ..Default::default()
            })
        };
        assert_eq!(ids(&since("2000-01-01 00:00:00")).len(), 4, "{name}");
        assert!(ids(&since("9999-01-01 00:00:00")).is_empty(), "{name}");

        // Filters combine, and the count describes the same rows as the page.
        let combined = with(TaskFilter {
            text: Some("blocked".to_string()),
            readiness: Some(Readiness::Ready),
            ..Default::default()
        });
        assert_eq!(
            ids(&combined),
            vec![blocked],
            "{name}: ready since its blocker is done"
        );
        let high_ready = with(TaskFilter {
            priority: Some(Priority::High),
            readiness: Some(Readiness::Ready),
            ..Default::default()
        });
        assert_eq!(ids(&high_ready), vec![design], "{name}");
        let all_ready = with(TaskFilter {
            readiness: Some(Readiness::Ready),
            ..Default::default()
        });
        assert_eq!(repo.count_tasks(&all_ready).unwrap(), 3, "{name}");
        assert_eq!(
            repo.list_tasks_page(&all_ready, 2, 2).unwrap().len(),
            1,
            "{name}"
        );
    });
}

/// Builds a store with every entity a snapshot must carry, then returns it.
fn snapshot_fixture(repo: &dyn Repository) -> i64 {
    let project = repo
        .create_project("P", "description", Some("/tmp/workspace"))
        .unwrap();
    let pid = project.id.unwrap();
    repo.create_project("Q", "", None).unwrap();
    let v1 = repo.default_version_id(pid).unwrap();
    let v2 = repo
        .create_version(pid, "v2.0.0", "next")
        .unwrap()
        .id
        .unwrap();
    let done = repo
        .create_task(pid, v1, "Done", "", Status::Done, Priority::High)
        .unwrap()
        .id
        .unwrap();
    let todo = repo
        .create_task(pid, v1, "Todo", "", Status::Todo, Priority::Low)
        .unwrap()
        .id
        .unwrap();
    repo.create_task(pid, v2, "Later", "", Status::Todo, Priority::Medium)
        .unwrap();
    repo.add_dependency(todo, done).unwrap();
    repo.add_task_note(todo, "kept note").unwrap();
    repo.create_version_summary(v2, "frozen", "{\"tasks\":[]}")
        .unwrap();
    pid
}

#[test]
fn snapshot_round_trip_preserves_every_entity_and_its_links() {
    for_each_repo(|name, repo| {
        let pid = snapshot_fixture(repo);
        let first = repo.export_snapshot().unwrap();
        assert_eq!(first.projects.len(), 2, "{name}");
        assert_eq!(first.versions.len(), 3, "{name}");
        assert_eq!(first.tasks.len(), 3, "{name}");
        assert_eq!(first.notes.len(), 1, "{name}");
        assert_eq!(first.dependencies.len(), 1, "{name}");
        assert_eq!(first.summaries.len(), 1, "{name}");

        // Wipe the store through an import of the snapshot with replace.
        repo.create_project("noise", "", None).unwrap();
        let counts = repo.import_snapshot(&first, true).unwrap();
        assert_eq!(counts, first.counts(), "{name}");

        let second = repo.export_snapshot().unwrap();
        assert_eq!(first.projects, second.projects, "{name}");
        assert_eq!(first.versions, second.versions, "{name}");
        assert_eq!(first.tasks, second.tasks, "{name}");
        assert_eq!(first.notes, second.notes, "{name}");
        assert_eq!(first.dependencies, second.dependencies, "{name}");
        assert_eq!(first.summaries, second.summaries, "{name}");

        // Relationships survive the round trip, not just the rows.
        let project = repo.get_project(pid).unwrap();
        assert_eq!(project.working_dir.as_deref(), Some("/tmp/workspace"));
        assert_eq!(repo.list_task_notes(2).unwrap()[0].content, "kept note");
        assert_eq!(repo.get_dependencies(2).unwrap(), vec![1]);
        // Id allocation continues after the highest imported id.
        let fresh = repo.create_project("fresh", "", None).unwrap();
        assert!(fresh.id.unwrap() > 2, "{name}: {:?}", fresh.id);
    });
}

#[test]
fn snapshot_import_into_a_non_empty_store_requires_replace() {
    for_each_repo(|name, repo| {
        snapshot_fixture(repo);
        let empty = StubRepository::default().export_snapshot().unwrap();
        let error = repo.import_snapshot(&empty, false).unwrap_err();
        assert!(
            matches!(error, AppError::Validation(ref message) if message.contains("replace")),
            "{name}: {error:?}"
        );
        assert_eq!(repo.list_projects().unwrap().len(), 2, "{name}");
    });
}

#[test]
fn snapshot_import_rejects_broken_references_without_writing() {
    for_each_repo(|name, repo| {
        let mut snapshot = StubRepository::default().export_snapshot().unwrap();
        snapshot.projects.push(Project {
            id: Some(1),
            name: "P".to_string(),
            description: String::new(),
            created_at: "2026-01-01 00:00:00".to_string(),
            working_dir: None,
        });
        snapshot.tasks.push(Task {
            id: Some(1),
            project_id: 1,
            version_id: 99,
            name: "orphan".to_string(),
            description: String::new(),
            status: Status::Todo,
            priority: Priority::Medium,
            created_at: "2026-01-01 00:00:00".to_string(),
            completed_at: None,
        });
        let error = repo.import_snapshot(&snapshot, true).unwrap_err();
        assert!(
            matches!(error, AppError::Validation(_)),
            "{name}: expected a validation error, got {error:?}"
        );
        assert!(repo.list_projects().unwrap().is_empty(), "{name}");
    });
}

#[test]
fn snapshot_import_rejects_records_without_ids() {
    for_each_repo(|name, repo| {
        let mut snapshot = StubRepository::default().export_snapshot().unwrap();
        snapshot.projects.push(Project {
            id: None,
            name: "P".to_string(),
            description: String::new(),
            created_at: "2026-01-01 00:00:00".to_string(),
            working_dir: None,
        });
        let error = repo.import_snapshot(&snapshot, true).unwrap_err();
        assert!(
            matches!(error, AppError::Validation(_)),
            "{name}: expected a validation error, got {error:?}"
        );
    });
}

#[test]
fn snapshot_import_rejects_a_cycle_between_tasks() {
    for_each_repo(|name, repo| {
        let mut snapshot = StubRepository::default().export_snapshot().unwrap();
        snapshot.projects.push(Project {
            id: Some(1),
            name: "P".to_string(),
            description: String::new(),
            created_at: "2026-01-01 00:00:00".to_string(),
            working_dir: None,
        });
        snapshot.versions.push(crate::domain::version::Version {
            id: Some(1),
            project_id: 1,
            name: "v1.0.0".to_string(),
            description: String::new(),
            status: crate::domain::version::VersionStatus::Open,
            created_at: "2026-01-01 00:00:00".to_string(),
        });
        for id in [1, 2] {
            snapshot.tasks.push(Task {
                id: Some(id),
                project_id: 1,
                version_id: 1,
                name: format!("T{id}"),
                description: String::new(),
                status: Status::Todo,
                priority: Priority::Low,
                created_at: "2026-01-01 00:00:00".to_string(),
                completed_at: None,
            });
        }
        snapshot
            .dependencies
            .push(crate::domain::task::TaskDependency {
                task_id: 1,
                depends_on_id: 2,
            });
        snapshot
            .dependencies
            .push(crate::domain::task::TaskDependency {
                task_id: 2,
                depends_on_id: 1,
            });
        let error = repo.import_snapshot(&snapshot, true).unwrap_err();
        assert!(
            matches!(error, AppError::Validation(ref message) if message.contains("cycle")),
            "{name}: {error:?}"
        );
    });
}

#[test]
fn agent_runs_are_listed_newest_first_and_keep_their_metadata() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let first = repo
            .begin_agent_run(task_id, "claude", "sess-1")
            .unwrap_or_else(|e| panic!("{name}: cannot begin the first run: {e}"));
        let second = repo.begin_agent_run(task_id, "codex", "sess-2").unwrap();
        assert_eq!(first.status, AgentRunStatus::Running, "{name}");
        assert_eq!(first.task_id, task_id, "{name}");
        assert_eq!(first.agent_profile, "claude", "{name}");
        assert_eq!(first.session_id, "sess-1", "{name}");
        assert!(first.finished_at.is_none(), "{name}");
        assert!(first.transcript_path.is_none(), "{name}");

        repo.set_agent_run_transcript(first.id.unwrap(), "/tmp/1.jsonl")
            .unwrap();
        assert!(first.model.is_none(), "{name}");
        repo.set_agent_run_model(first.id.unwrap(), Some("sonnet"))
            .unwrap();
        let fetched = repo.get_agent_run(first.id.unwrap()).unwrap();
        assert_eq!(fetched.transcript_path.as_deref(), Some("/tmp/1.jsonl"));
        assert_eq!(fetched.model.as_deref(), Some("sonnet"), "{name}");
        repo.set_agent_run_model(first.id.unwrap(), None).unwrap();
        assert!(
            repo.get_agent_run(first.id.unwrap())
                .unwrap()
                .model
                .is_none(),
            "{name}"
        );

        let runs = repo.list_agent_runs(task_id).unwrap();
        assert_eq!(runs.len(), 2, "{name}");
        assert_eq!(runs[0].id, second.id, "{name}");
        assert_eq!(runs[1].id, first.id, "{name}");
        assert!(repo.list_agent_runs(999).unwrap().is_empty(), "{name}");
    });
}

#[test]
fn finishing_an_agent_run_records_the_note_once() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let run = repo.begin_agent_run(task_id, "claude", "sess-1").unwrap();
        let run_id = run.id.unwrap();

        let finished = repo
            .finish_agent_run(
                run_id,
                AgentRunStatus::Finished,
                Some("end_turn"),
                "Agent run finished with claude (end_turn).",
                "Agent run finished with claude (end_turn).\n\nImplemented.",
            )
            .unwrap_or_else(|e| panic!("{name}: cannot finish the run: {e}"));
        assert_eq!(finished.status, AgentRunStatus::Finished, "{name}");
        assert_eq!(finished.stop_reason.as_deref(), Some("end_turn"));
        assert!(finished.finished_at.is_some(), "{name}");
        assert_eq!(
            finished.summary.as_deref(),
            Some("Agent run finished with claude (end_turn)."),
            "{name}"
        );
        let notes = repo.list_task_notes(task_id).unwrap();
        assert_eq!(notes.len(), 1, "{name}");
        assert!(notes[0].content.contains("Implemented."), "{name}");

        // A retried finish is a no-op: same row, one note.
        let again = repo
            .finish_agent_run(
                run_id,
                AgentRunStatus::Failed,
                None,
                "different",
                "different note",
            )
            .unwrap();
        assert_eq!(again.status, AgentRunStatus::Finished, "{name}");
        assert_eq!(again.summary, finished.summary, "{name}");
        assert_eq!(repo.list_task_notes(task_id).unwrap().len(), 1, "{name}");
    });
}

#[test]
fn an_agent_run_cannot_finish_while_running() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let run = repo.begin_agent_run(task_id, "claude", "sess-1").unwrap();
        let result = repo.finish_agent_run(
            run.id.unwrap(),
            AgentRunStatus::Running,
            None,
            "summary",
            "note",
        );
        assert!(
            matches!(result, Err(AppError::Validation(_))),
            "{name}: expected a validation error, got {result:?}"
        );
        assert_eq!(
            repo.get_agent_run(run.id.unwrap()).unwrap().status,
            AgentRunStatus::Running,
            "{name}"
        );
    });
}

fn run_workspace(path: &str) -> RunWorkspace {
    RunWorkspace {
        repository_path: "/tmp/checkout".to_string(),
        path: path.to_string(),
        branch: "pmp/task-1-run-1".to_string(),
        base_commit: "abcdef1234567890".to_string(),
        state: CleanupState::Active,
    }
}

#[test]
fn reopening_an_agent_run_only_accepts_terminal_retained_workspaces() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let running = repo.begin_agent_run(task_id, "claude", "sess-run").unwrap();
        let run_id = running.id.unwrap();
        repo.attach_agent_run_workspace(run_id, &run_workspace("/tmp/worktrees/run-1"))
            .unwrap();

        let error = repo
            .reopen_agent_run(run_id)
            .expect_err("a running row cannot be reopened");
        assert!(
            matches!(error, AppError::Validation(_)),
            "{name}: expected validation, got {error:?}"
        );
        assert_eq!(
            repo.get_agent_run(run_id).unwrap().status,
            AgentRunStatus::Running,
            "{name}"
        );

        let finished = repo
            .finish_agent_run(
                run_id,
                AgentRunStatus::Finished,
                Some("end_turn"),
                "first summary",
                "first note",
            )
            .unwrap();
        assert_eq!(
            finished.workspace.unwrap().state,
            CleanupState::Retained,
            "{name}"
        );
        let notes_before = repo.list_task_notes(task_id).unwrap().len();
        let reopened = repo.reopen_agent_run(run_id).unwrap_or_else(|error| {
            panic!("{name}: cannot reopen a terminal retained run: {error}")
        });
        assert_eq!(reopened.status, AgentRunStatus::Running, "{name}");
        assert_eq!(
            reopened.workspace.as_ref().map(|workspace| workspace.state),
            Some(CleanupState::Active),
            "{name}"
        );
        assert!(reopened.finished_at.is_none(), "{name}");
        assert!(reopened.stop_reason.is_none(), "{name}");
        assert!(reopened.summary.is_none(), "{name}");
        assert_eq!(
            repo.get_task(task_id).unwrap().status,
            Status::InProgress,
            "{name}: the first follow-up marks the task in progress atomically"
        );
        assert_eq!(
            repo.list_task_notes(task_id).unwrap().len(),
            notes_before,
            "{name}: reopening does not write a note"
        );

        let finished_again = repo
            .finish_agent_run(
                run_id,
                AgentRunStatus::Finished,
                Some("end_turn"),
                "second summary",
                "second note",
            )
            .unwrap_or_else(|error| panic!("{name}: cannot finish reopened run: {error}"));
        assert_eq!(finished_again.status, AgentRunStatus::Finished, "{name}");
        assert_eq!(
            finished_again
                .workspace
                .as_ref()
                .map(|workspace| workspace.state),
            Some(CleanupState::Retained),
            "{name}"
        );
        assert_eq!(
            repo.list_task_notes(task_id).unwrap().len(),
            notes_before + 1,
            "{name}: the next finish writes one note"
        );

        repo.update_task_status(task_id, Status::Done).unwrap();
        let notes_done = repo.list_task_notes(task_id).unwrap().len();
        let error = repo
            .reopen_agent_run(run_id)
            .expect_err("a done task cannot reopen its run");
        assert!(
            matches!(error, AppError::Validation(ref message) if message.contains("already done")),
            "{name}: expected done validation, got {error:?}"
        );
        let refused = repo.get_agent_run(run_id).unwrap();
        assert_eq!(refused.status, AgentRunStatus::Finished, "{name}");
        assert_eq!(
            refused.workspace.as_ref().map(|workspace| workspace.state),
            Some(CleanupState::Retained),
            "{name}"
        );
        assert_eq!(
            repo.get_task(task_id).unwrap().status,
            Status::Done,
            "{name}"
        );
        assert_eq!(
            repo.list_task_notes(task_id).unwrap().len(),
            notes_done,
            "{name}: a refused reopen writes no note"
        );

        for state in [CleanupState::Removed, CleanupState::BranchRemoved] {
            repo.set_agent_run_cleanup_state(run_id, state).unwrap();
            let error = repo
                .reopen_agent_run(run_id)
                .expect_err("only retained worktrees can be reopened");
            assert!(
                matches!(error, AppError::Validation(_)),
                "{name}: {state:?} should be rejected, got {error:?}"
            );
            assert_eq!(
                repo.get_agent_run(run_id).unwrap().status,
                AgentRunStatus::Finished,
                "{name}: a refused reopen leaves the row unchanged"
            );
        }

        let bare = repo
            .begin_agent_run(task_id, "claude", "sess-bare")
            .unwrap_or_else(|error| panic!("{name}: cannot begin bare run: {error}"));
        repo.finish_agent_run(
            bare.id.unwrap(),
            AgentRunStatus::Failed,
            None,
            "failed",
            "failed note",
        )
        .unwrap();
        let error = repo
            .reopen_agent_run(bare.id.unwrap())
            .expect_err("a run without a worktree cannot be reopened");
        assert!(
            matches!(error, AppError::Validation(_)),
            "{name}: expected validation, got {error:?}"
        );
        assert_eq!(
            repo.resume_agent_run(bare.id.unwrap()).unwrap_err().code(),
            ErrorCode::Validation,
            "{name}: resume alias uses the same transition"
        );
    });
}

#[test]
fn deleting_a_task_cascades_its_agent_runs() {
    for_each_repo(|name, repo| {
        let task_id = create_task(repo);
        let run = repo.begin_agent_run(task_id, "claude", "sess-1").unwrap();
        repo.delete_task(task_id).unwrap();
        assert!(
            matches!(repo.get_agent_run(run.id.unwrap()), Err(AppError::NotFound)),
            "{name}: the run must be gone"
        );
        assert!(repo.list_agent_runs(task_id).unwrap().is_empty(), "{name}");
    });
}

// ---- create_tasks_batch (M5): atomic planning of a whole version ----

fn batch_item(key: &str, depends_on: Vec<BatchDependency>) -> TaskBatchItem {
    TaskBatchItem {
        key: key.to_string(),
        name: format!("Task {key}"),
        context: "ctx".to_string(),
        requirements: "req".to_string(),
        benefits: "ben".to_string(),
        priority: Priority::Medium,
        depends_on,
    }
}

fn batch_key(key: &str) -> BatchDependency {
    BatchDependency::Key(key.to_string())
}

/// A project with its default version, returned as `(project_id, version_id)`.
fn batch_project(repo: &dyn Repository) -> (i64, i64) {
    let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
    (pid, repo.default_version_id(pid).unwrap())
}

fn assert_batch_error(name: &str, error: &AppError, index: Option<usize>, code: ErrorCode) {
    let info = error.info();
    assert_eq!(
        (info.index, info.code),
        (index, code),
        "{name}: unexpected error {error:?}"
    );
}

#[test]
fn create_tasks_batch_stores_the_plan_with_forward_and_existing_dependencies() {
    for_each_repo(|name, repo| {
        let (pid, v) = batch_project(repo);
        let existing = create_task_in(repo, pid, v, "Existing");
        let items = vec![
            batch_item("api", vec![batch_key("db"), BatchDependency::Id(existing)]),
            batch_item("db", vec![]),
        ];

        let created = repo.create_tasks_batch(pid, v, &items).unwrap();

        assert_eq!(created.len(), 2, "{name}");
        assert_eq!(created[0].name, "Task api", "{name}");
        assert_eq!(created[1].name, "Task db", "{name}");
        assert!(
            created.iter().all(|t| t.status == Status::Todo),
            "{name}: batch tasks start as todo"
        );
        let (api, db) = (created[0].id.unwrap(), created[1].id.unwrap());
        assert_eq!(repo.get_task(api).unwrap().name, "Task api", "{name}");
        let mut blockers = repo.get_dependencies(api).unwrap();
        blockers.sort_unstable();
        let mut expected = vec![db, existing];
        expected.sort_unstable();
        assert_eq!(blockers, expected, "{name}");
        assert_eq!(repo.get_dependents(existing).unwrap(), vec![api], "{name}");
    });
}

#[test]
fn create_tasks_batch_with_an_invalid_element_stores_nothing() {
    for_each_repo(|name, repo| {
        let (pid, v) = batch_project(repo);
        let kept = create_task_in(repo, pid, v, "Kept");
        let mut bad = batch_item("c", vec![]);
        bad.name = "   ".to_string();
        let items = vec![
            batch_item("a", vec![batch_key("b")]),
            batch_item("b", vec![BatchDependency::Id(kept)]),
            bad,
        ];

        let error = repo.create_tasks_batch(pid, v, &items).unwrap_err();

        assert_batch_error(name, &error, Some(2), ErrorCode::Validation);
        let names: Vec<String> = repo
            .list_tasks_by_project(pid)
            .unwrap()
            .into_iter()
            .map(|t| t.name)
            .collect();
        assert_eq!(names, vec!["Kept".to_string()], "{name}: no partial batch");
        assert!(repo.get_dependents(kept).unwrap().is_empty(), "{name}");
    });
}

#[test]
fn create_tasks_batch_detects_cycles_between_new_tasks() {
    for_each_repo(|name, repo| {
        let (pid, v) = batch_project(repo);
        // 0 -> 1 -> 2 -> 1: the cycle is 1 <-> 2; item 0 only leads into it.
        let items = vec![
            batch_item("top", vec![batch_key("a")]),
            batch_item("a", vec![batch_key("b")]),
            batch_item("b", vec![batch_key("a")]),
        ];

        let error = repo.create_tasks_batch(pid, v, &items).unwrap_err();

        assert_batch_error(name, &error, Some(1), ErrorCode::DependencyCycle);
        assert!(
            repo.list_tasks_by_project(pid).unwrap().is_empty(),
            "{name}"
        );
    });
}

#[test]
fn create_tasks_batch_rejects_a_task_that_depends_on_itself() {
    for_each_repo(|name, repo| {
        let (pid, v) = batch_project(repo);
        let items = vec![
            batch_item("a", vec![]),
            batch_item("b", vec![batch_key("b")]),
        ];

        let error = repo.create_tasks_batch(pid, v, &items).unwrap_err();

        assert_batch_error(name, &error, Some(1), ErrorCode::DependencyCycle);
        assert!(
            repo.list_tasks_by_project(pid).unwrap().is_empty(),
            "{name}"
        );
    });
}

#[test]
fn create_tasks_batch_rejects_dependencies_outside_the_version() {
    for_each_repo(|name, repo| {
        let (pid, v) = batch_project(repo);
        let other_version = repo.create_version(pid, "v2.0.0", "").unwrap().id.unwrap();
        let foreign = create_task_in(repo, pid, other_version, "Foreign");
        let items = vec![
            batch_item("a", vec![]),
            batch_item("b", vec![BatchDependency::Id(foreign)]),
        ];

        let error = repo.create_tasks_batch(pid, v, &items).unwrap_err();

        assert_batch_error(name, &error, Some(1), ErrorCode::Validation);
        assert_eq!(repo.list_tasks_by_version(v).unwrap().len(), 0, "{name}");
    });
}

#[test]
fn create_tasks_batch_rejects_unknown_and_duplicate_keys() {
    for_each_repo(|name, repo| {
        let (pid, v) = batch_project(repo);

        let unknown = vec![batch_item("a", vec![batch_key("ghost")])];
        let error = repo.create_tasks_batch(pid, v, &unknown).unwrap_err();
        assert_batch_error(name, &error, Some(0), ErrorCode::Validation);

        let duplicate = vec![batch_item("a", vec![]), batch_item("a", vec![])];
        let error = repo.create_tasks_batch(pid, v, &duplicate).unwrap_err();
        assert_batch_error(name, &error, Some(1), ErrorCode::Validation);

        assert!(
            repo.list_tasks_by_project(pid).unwrap().is_empty(),
            "{name}"
        );
    });
}

#[test]
fn create_tasks_batch_without_index_for_batch_level_failures() {
    for_each_repo(|name, repo| {
        let (pid, v) = batch_project(repo);
        let other = repo.create_project("Q", "", None).unwrap().id.unwrap();
        let other_version = repo.default_version_id(other).unwrap();

        let empty = repo.create_tasks_batch(pid, v, &[]).unwrap_err();
        assert_batch_error(name, &empty, None, ErrorCode::Validation);

        let items = vec![batch_item("a", vec![])];
        let wrong_project = repo
            .create_tasks_batch(pid, other_version, &items)
            .unwrap_err();
        assert_batch_error(name, &wrong_project, None, ErrorCode::Validation);

        assert!(
            repo.list_tasks_by_project(pid).unwrap().is_empty(),
            "{name}"
        );
        assert!(
            repo.list_tasks_by_project(other).unwrap().is_empty(),
            "{name}"
        );
    });
}

#[test]
fn create_tasks_batch_keeps_the_tasks_already_in_the_version_intact() {
    for_each_repo(|name, repo| {
        let (pid, v) = batch_project(repo);
        let existing = create_task_in(repo, pid, v, "Existing");
        // The first element is valid; the second one fails. The first must not survive.
        let items = vec![
            batch_item("a", vec![BatchDependency::Id(existing)]),
            batch_item("b", vec![BatchDependency::Id(existing), batch_key("zz")]),
        ];

        assert!(repo.create_tasks_batch(pid, v, &items).is_err(), "{name}");

        let tasks = repo.list_tasks_by_version(v).unwrap();
        assert_eq!(tasks.len(), 1, "{name}");
        assert!(repo.get_dependents(existing).unwrap().is_empty(), "{name}");
    });
}

fn create_task_in(repo: &dyn Repository, pid: i64, version: i64, name: &str) -> i64 {
    repo.create_task(pid, version, name, "", Status::Todo, Priority::Medium)
        .unwrap()
        .id
        .unwrap()
}
