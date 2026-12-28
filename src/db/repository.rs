// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
use std::collections::{HashMap, HashSet};

use crate::domain::agent_run::{AgentRun, AgentRunStatus, CleanupState, RunWorkspace};
use crate::domain::error::AppError;
use crate::domain::policy::{CompactService, CompactionQueries, VersionPolicy, VersionQueries};
use crate::domain::project::Project;
use crate::domain::snapshot::{DataSnapshot, SnapshotCounts};
use crate::domain::task::{Priority, Status, Task, TaskNote};
use crate::domain::task_batch::TaskBatchItem;
use crate::domain::version::{Version, VersionStatus};
use crate::domain::version_summary::VersionSummary;

/// Maximum number of rows returned by an unpaginated list query. Callers that
/// legitimately need more must page explicitly; failing loudly is safer than
/// silently truncating a compaction snapshot.
pub const MAX_LIST_ROWS: usize = 10_000;

/// Upper bound used in SQL so a list query never loads more than one row past
/// [`MAX_LIST_ROWS`], which is enough to report the overflow.
pub(crate) const LIST_LIMIT: usize = MAX_LIST_ROWS + 1;

/// Filter for a paginated task listing. Every field except `project_id` is
/// optional and narrows the result; each backend applies all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskFilter {
    pub project_id: i64,
    pub version_id: Option<i64>,
    pub status: Option<Status>,
    pub priority: Option<Priority>,
    /// Case-insensitive substring searched in the name, the description and
    /// the notes of each task. Letters fold beyond ASCII (`É` matches `é`).
    pub text: Option<String>,
    /// Only the tasks with these ids.
    pub ids: Option<Vec<i64>>,
    /// Ready (todo, every dependency done) or blocked (some dependency not done).
    pub readiness: Option<Readiness>,
    /// Tasks created, completed or noted at or after this UTC timestamp
    /// (`YYYY-MM-DD HH:MM:SS`; the application layer normalizes client input).
    pub touched_since: Option<String>,
}

/// Dependency state of a task, as seen by [`TaskFilter::readiness`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    Blocked,
}

/// Rejects a list that exceeded [`MAX_LIST_ROWS`] instead of returning a
/// partial result.
pub(crate) fn check_list_size<T>(rows: Vec<T>) -> Result<Vec<T>, AppError> {
    if rows.len() > MAX_LIST_ROWS {
        return Err(AppError::Validation(format!(
            "too many rows to list (limit {MAX_LIST_ROWS}); narrow the query"
        )));
    }
    Ok(rows)
}

/// Project persistence: projects and their deletion.
pub trait ProjectRepository {
    fn list_projects(&self) -> Result<Vec<Project>, AppError>;

    fn create_project(
        &self,
        name: &str,
        description: &str,
        working_dir: Option<&str>,
    ) -> Result<Project, AppError>;

    fn update_project(
        &self,
        id: i64,
        name: &str,
        description: &str,
        working_dir: Option<&str>,
    ) -> Result<Project, AppError>;

    fn get_project(&self, id: i64) -> Result<Project, AppError>;

    fn delete_project(&self, id: i64) -> Result<(), AppError>;
}

/// Version persistence: release lines of a project.
pub trait VersionRepository {
    /// Lists the versions of a project with active (`Open`) ones first, then
    /// `Backlog`, then `Released`; newest first within each group.
    fn list_versions_by_project(&self, project_id: i64) -> Result<Vec<Version>, AppError>;

    /// Creates a version with an explicit status in a single write, so the
    /// version never exists in an intermediate state.
    fn create_version_with_status(
        &self,
        project_id: i64,
        name: &str,
        description: &str,
        status: VersionStatus,
    ) -> Result<Version, AppError>;

    /// Creates a version in `Backlog`, the planning state before it becomes
    /// `Open`.
    fn create_version(
        &self,
        project_id: i64,
        name: &str,
        description: &str,
    ) -> Result<Version, AppError> {
        self.create_version_with_status(project_id, name, description, VersionStatus::Backlog)
    }

    fn get_version(&self, id: i64) -> Result<Version, AppError>;

    fn update_version(
        &self,
        id: i64,
        name: &str,
        description: &str,
        status: VersionStatus,
    ) -> Result<Version, AppError>;

    fn delete_version(&self, id: i64) -> Result<(), AppError>;
}

/// Task persistence, including status, priority and moves between versions.
pub trait TaskRepository {
    fn list_tasks_by_project(&self, project_id: i64) -> Result<Vec<Task>, AppError>;

    fn list_tasks_by_version(&self, version_id: i64) -> Result<Vec<Task>, AppError>;

    /// Paginated, filtered task listing used by the MCP server. Every backend
    /// must apply `filter` identically (the contract tests check it).
    fn list_tasks_page(
        &self,
        filter: &TaskFilter,
        limit: u32,
        offset: u32,
    ) -> Result<Vec<Task>, AppError>;

    /// Total number of tasks matching `filter`, for pagination metadata.
    fn count_tasks(&self, filter: &TaskFilter) -> Result<u64, AppError>;

    /// Todo tasks of a project, optionally restricted to one version, whose
    /// dependencies are all Done. Highest priority first, then lowest id.
    fn list_ready_tasks(
        &self,
        project_id: i64,
        version_id: Option<i64>,
    ) -> Result<Vec<Task>, AppError>;

    /// Atomically picks the first ready task (same order as
    /// [`list_ready_tasks`](Self::list_ready_tasks)), moves it to `InProgress`
    /// and, when given, records `note` as its start note. Selection and writes
    /// happen under one write lock, so two callers never claim the same task.
    /// Returns [`AppError::NoReadyTask`] when nothing is ready; nothing changes.
    fn claim_next_ready_task(
        &self,
        project_id: i64,
        version_id: Option<i64>,
        note: Option<&str>,
    ) -> Result<Task, AppError>;

    fn create_task(
        &self,
        project_id: i64,
        version_id: i64,
        name: &str,
        description: &str,
        status: Status,
        priority: Priority,
    ) -> Result<Task, AppError>;

    fn get_task(&self, id: i64) -> Result<Task, AppError>;

    /// Creates every task of `items` in `version_id` (all start as `Todo`) and
    /// their dependencies, in one write transaction. The batch is planned with
    /// [`crate::domain::task_batch::plan`] against the tasks already in the
    /// version. Any failure leaves the store unchanged; element failures carry
    /// their index in [`AppError::BatchItem`]. Returns the tasks in batch order.
    fn create_tasks_batch(
        &self,
        project_id: i64,
        version_id: i64,
        items: &[TaskBatchItem],
    ) -> Result<Vec<Task>, AppError>;

    fn update_task(
        &self,
        id: i64,
        name: &str,
        description: &str,
        status: Status,
        priority: Priority,
    ) -> Result<Task, AppError>;

    fn update_task_status(&self, id: i64, new_status: Status) -> Result<Task, AppError>;

    fn update_task_priority(&self, id: i64, priority: Priority) -> Result<Task, AppError>;

    /// Reassigns a task to another version of its own project. Only `version_id`
    /// changes. Moving to the current version is a no-op. Tasks that have
    /// dependencies or dependents are rejected: those edges must stay within
    /// one version, so they have to be removed first.
    fn move_task(&self, task_id: i64, version_id: i64) -> Result<Task, AppError>;

    fn delete_task(&self, id: i64) -> Result<(), AppError>;

    /// Deletes only the `Done` tasks of a version in bulk. Dependencies and
    /// notes of the removed tasks are cascade-deleted, including edges from
    /// `Todo` tasks that depended on them. Tasks in other states are kept.
    fn delete_done_tasks_by_version(&self, version_id: i64) -> Result<(), AppError>;
}

/// Counts of the direct edges around one task: how many it waits for and how
/// many wait for it. Absent tasks count as zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DependencyCounts {
    pub depends_on: u32,
    pub blocks: u32,
}

/// Dependency edges between tasks of the same version.
pub trait DependencyRepository {
    fn add_dependency(&self, task_id: i64, depends_on_id: i64) -> Result<(), AppError>;

    fn remove_dependency(&self, task_id: i64, depends_on_id: i64) -> Result<(), AppError>;

    /// Replaces the full set of tasks that `task_id` depends on, atomically.
    /// Validates the whole set before writing; on error nothing changes.
    fn set_dependencies(&self, task_id: i64, depends_on_ids: &[i64]) -> Result<(), AppError>;

    fn get_dependencies(&self, task_id: i64) -> Result<Vec<i64>, AppError>;

    fn has_incomplete_dependencies(&self, task_id: i64) -> Result<bool, AppError>;

    fn get_dependents(&self, task_id: i64) -> Result<Vec<i64>, AppError>;

    /// Counts the direct dependencies and dependents of many tasks at once,
    /// with one aggregated query. Ids without edges are omitted from the map,
    /// so callers use [`DependencyCounts::default`] for them.
    fn dependency_counts(
        &self,
        task_ids: &[i64],
    ) -> Result<HashMap<i64, DependencyCounts>, AppError>;

    fn would_create_cycle(&self, task_id: i64, candidate_id: i64) -> Result<bool, AppError>;
}

/// Notes attached to a task.
pub trait NoteRepository {
    fn list_task_notes(&self, task_id: i64) -> Result<Vec<TaskNote>, AppError>;

    fn add_task_note(&self, task_id: i64, content: &str) -> Result<TaskNote, AppError>;

    /// One note by id. Used to resolve its task before scoped operations.
    fn get_task_note(&self, note_id: i64) -> Result<TaskNote, AppError>;

    fn delete_task_note(&self, note_id: i64) -> Result<(), AppError>;
}

/// Agent runs: the persisted history of task implementations.
pub trait RunRepository {
    /// Inserts a `running` run and returns it with its id and start time.
    fn begin_agent_run(
        &self,
        task_id: i64,
        agent_profile: &str,
        session_id: &str,
    ) -> Result<AgentRun, AppError>;

    /// Links the run to the file that holds its streamed updates.
    fn set_agent_run_transcript(&self, run_id: i64, transcript_path: &str) -> Result<(), AppError>;

    /// Stores the ACP session id once the agent has created it. The row is
    /// begun before the launch, when the session does not exist yet.
    fn set_agent_run_session(&self, run_id: i64, session_id: &str) -> Result<(), AppError>;

    /// Records the effective model chosen for the session (C21). `None`
    /// clears it, e.g. when the agent announced no model selector.
    fn set_agent_run_model(&self, run_id: i64, model: Option<&str>) -> Result<(), AppError>;

    /// Records the isolated workspace of a run and marks it `active`.
    fn attach_agent_run_workspace(
        &self,
        run_id: i64,
        workspace: &RunWorkspace,
    ) -> Result<(), AppError>;

    /// Reopens a terminal run that still keeps its worktree for its first
    /// follow-up. In one transaction it refuses a done task, moves the task to
    /// `in_progress`, and only then changes a terminal row with
    /// `cleanup_state = retained` back to `running` with `cleanup_state =
    /// active`. The cleared terminal fields keep the row consistent with a
    /// live run; no note is written.
    fn reopen_agent_run(&self, run_id: i64) -> Result<AgentRun, AppError>;

    /// Alias of [`RunRepository::reopen_agent_run`] for callers that name the
    /// operation after the resumed session.
    fn resume_agent_run(&self, run_id: i64) -> Result<AgentRun, AppError> {
        self.reopen_agent_run(run_id)
    }

    /// Changes where the work of a run is kept after its cleanup.
    fn set_agent_run_cleanup_state(&self, run_id: i64, state: CleanupState)
    -> Result<(), AppError>;

    /// Closes a run and, when it was still `running`, records `note` on the
    /// task in the same transaction. Calling it again for a terminal run is a
    /// no-op that returns the stored row, so a retried finish never duplicates
    /// the note.
    fn finish_agent_run(
        &self,
        run_id: i64,
        status: AgentRunStatus,
        stop_reason: Option<&str>,
        summary: &str,
        note: &str,
    ) -> Result<AgentRun, AppError>;

    /// Runs of a task, newest first.
    fn list_agent_runs(&self, task_id: i64) -> Result<Vec<AgentRun>, AppError>;

    fn get_agent_run(&self, run_id: i64) -> Result<AgentRun, AppError>;
}

/// Frozen version summaries and compaction.
pub trait SummaryRepository {
    fn list_version_summaries(&self, version_id: i64) -> Result<Vec<VersionSummary>, AppError>;

    fn get_version_summary(&self, id: i64) -> Result<VersionSummary, AppError>;

    fn create_version_summary(
        &self,
        version_id: i64,
        summary: &str,
        snapshot_json: &str,
    ) -> Result<VersionSummary, AppError>;

    fn delete_version_summary(&self, id: i64) -> Result<(), AppError>;

    /// Atomically compacts a version: replaces its previous summary (if any),
    /// stores the new one and deletes its `Done` tasks. Either all of these
    /// writes are applied or none is; on error the version is left unchanged.
    fn compact_version(
        &self,
        version_id: i64,
        summary: &str,
        snapshot_json: &str,
    ) -> Result<VersionSummary, AppError>;
}

/// Whole-store snapshots: the portable JSON backup of A8.
pub trait SnapshotRepository {
    /// Reads every project, version, task, note, dependency and summary in one
    /// consistent view, stamped with the format metadata of this build.
    fn export_snapshot(&self) -> Result<DataSnapshot, AppError>;

    /// Validates `snapshot` and writes it in one transaction. Without `replace`
    /// a store that already holds projects is rejected and nothing is written.
    /// Ids are preserved, so every relationship survives the round trip.
    fn import_snapshot(
        &self,
        snapshot: &DataSnapshot,
        replace: bool,
    ) -> Result<SnapshotCounts, AppError>;
}

/// The full persistence port: every aggregate interface. Implementations
/// provide the aggregate traits; this one is implemented for all of them.
/// Business rules live in `domain::policy` and are reached through
/// [`RepositoryPolicy`].
pub trait Repository:
    ProjectRepository
    + VersionRepository
    + TaskRepository
    + DependencyRepository
    + NoteRepository
    + RunRepository
    + SummaryRepository
    + SnapshotRepository
    + Send
    + Sync
{
    /// The dependencies of `task_id` that are not Done yet. Same rule as
    /// [`DependencyRepository::has_incomplete_dependencies`], but returns the
    /// blockers so an error can tell the client which tasks to finish first.
    fn incomplete_dependencies(&self, task_id: i64) -> Result<Vec<i64>, AppError> {
        let mut blockers = Vec::new();
        for dependency in self.get_dependencies(task_id)? {
            if self.get_task(dependency)?.status != Status::Done {
                blockers.push(dependency);
            }
        }
        Ok(blockers)
    }
}

impl<T> Repository for T where
    T: ProjectRepository
        + VersionRepository
        + TaskRepository
        + DependencyRepository
        + NoteRepository
        + RunRepository
        + SummaryRepository
        + SnapshotRepository
        + Send
        + Sync
{
}

/// Validates that `task_id` may depend on exactly `depends_on_ids`, given the
/// current dependency `graph` (task id -> ids it depends on). The current edges
/// of `task_id` are replaced by the new set, so only cycles created by the new
/// set are reported. Tasks are not checked for existence or version here.
pub(crate) fn check_dependency_set(
    graph: &HashMap<i64, Vec<i64>>,
    task_id: i64,
    depends_on_ids: &[i64],
) -> Result<(), AppError> {
    let mut edges = graph.clone();
    edges.remove(&task_id);
    for &dep in depends_on_ids {
        if dep == task_id || reaches(&edges, dep, task_id) {
            return Err(AppError::DependencyCycle);
        }
        edges.entry(task_id).or_default().push(dep);
    }
    Ok(())
}

/// Returns true if `target` is reachable from `from` following dependency edges.
fn reaches(graph: &HashMap<i64, Vec<i64>>, from: i64, target: i64) -> bool {
    let mut visited = HashSet::new();
    let mut stack = vec![from];
    while let Some(current) = stack.pop() {
        if current == target {
            return true;
        }
        if !visited.insert(current) {
            continue;
        }
        if let Some(next) = graph.get(&current) {
            stack.extend(next);
        }
    }
    false
}

/// The rule for moving a task to `next_status`: a task cannot enter Done while
/// it has incomplete dependencies. Done to Done is a no-op and always allowed,
/// so a task finished before a new blocker was added keeps its status.
/// `incomplete_dependencies` is only called when the move enters Done; the ids
/// it returns travel with the error so a client can list the blockers.
/// Every `update_task` and `update_task_status` implementation calls this, so
/// the TUI and the MCP server get the same behaviour.
pub(crate) fn check_done_transition(
    current_status: Status,
    next_status: Status,
    incomplete_dependencies: impl FnOnce() -> Result<Vec<i64>, AppError>,
) -> Result<(), AppError> {
    if next_status != Status::Done || current_status == Status::Done {
        return Ok(());
    }
    let blockers = incomplete_dependencies()?;
    if !blockers.is_empty() {
        return Err(AppError::DependencyBlocked {
            message: "cannot mark task as done: it has incomplete dependencies".to_string(),
            blockers,
        });
    }
    Ok(())
}

/// Validates a task move to `target` (already loaded, so it exists). The
/// caller handles the no-op case where the task is already in `target`.
pub(crate) fn check_task_move(
    task: &Task,
    target: &Version,
    dependencies: &[i64],
    dependents: &[i64],
) -> Result<(), AppError> {
    if target.project_id != task.project_id {
        return Err(AppError::Validation(
            "version does not belong to the project".to_string(),
        ));
    }
    if !dependencies.is_empty() || !dependents.is_empty() {
        return Err(AppError::InvalidTransition(
            "task has dependencies or dependents; remove them before moving it, \
             because they must stay within the same version"
                .to_string(),
        ));
    }
    Ok(())
}

/// Removes duplicate ids while keeping the first occurrence order.
pub(crate) fn unique_ids(ids: &[i64]) -> Vec<i64> {
    let mut seen = HashSet::new();
    ids.iter().copied().filter(|id| seen.insert(*id)).collect()
}

/// Lets the domain policy read through any repository, so the rules run
/// against the same data the persistence port exposes.
impl<T: Repository + ?Sized> VersionQueries for T {
    fn list_versions_by_project(&self, project_id: i64) -> Result<Vec<Version>, AppError> {
        VersionRepository::list_versions_by_project(self, project_id)
    }
}

impl<T: Repository + ?Sized> CompactionQueries for T {
    fn get_version(&self, id: i64) -> Result<Version, AppError> {
        VersionRepository::get_version(self, id)
    }

    fn list_version_summaries(&self, version_id: i64) -> Result<Vec<VersionSummary>, AppError> {
        SummaryRepository::list_version_summaries(self, version_id)
    }

    fn list_tasks_by_version(&self, version_id: i64) -> Result<Vec<Task>, AppError> {
        TaskRepository::list_tasks_by_version(self, version_id)
    }

    fn list_task_notes(&self, task_id: i64) -> Result<Vec<TaskNote>, AppError> {
        NoteRepository::list_task_notes(self, task_id)
    }

    fn get_dependencies(&self, task_id: i64) -> Result<Vec<i64>, AppError> {
        DependencyRepository::get_dependencies(self, task_id)
    }
}

/// Convenience for callers that hold a repository: runs the domain rules in
/// `domain::policy` against it.
pub trait RepositoryPolicy {
    /// Suggests the next semver version name for the project.
    fn next_version_name(&self, project_id: i64) -> Result<String, AppError>;
    /// Version that receives tasks when none is chosen explicitly.
    fn default_version_id(&self, project_id: i64) -> Result<i64, AppError>;
    /// Validates the preconditions for compacting a version.
    fn can_compact(&self, version_id: i64) -> Result<(), AppError>;
    /// Builds the frozen JSON snapshot used on compaction.
    fn build_compact_snapshot(&self, version_id: i64) -> Result<String, AppError>;
}

impl<T: Repository + ?Sized> RepositoryPolicy for T {
    fn next_version_name(&self, project_id: i64) -> Result<String, AppError> {
        VersionPolicy::new(self).suggest_name(project_id)
    }

    fn default_version_id(&self, project_id: i64) -> Result<i64, AppError> {
        VersionPolicy::new(self).default_version_id(project_id)
    }

    fn can_compact(&self, version_id: i64) -> Result<(), AppError> {
        CompactService::new(self).can_compact(version_id)
    }

    fn build_compact_snapshot(&self, version_id: i64) -> Result<String, AppError> {
        CompactService::new(self).build_snapshot(version_id)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{Repository, check_done_transition};
    use crate::domain::error::AppError;
    use crate::domain::task::Status;

    #[test]
    fn repository_trait_is_object_safe() {
        let _: Option<Arc<dyn Repository>> = None;
    }

    #[test]
    fn done_transition_rule_covers_every_case() {
        let blocked = || Ok(vec![2, 5]);
        let clear = || Ok(Vec::new());
        // Entering Done with incomplete dependencies is rejected, with the ids.
        match check_done_transition(Status::Todo, Status::Done, blocked) {
            Err(AppError::DependencyBlocked { blockers, .. }) => assert_eq!(blockers, [2, 5]),
            other => panic!("expected dependency blocked, got {other:?}"),
        }
        // Entering Done without incomplete dependencies is allowed.
        assert!(check_done_transition(Status::Todo, Status::Done, clear).is_ok());
        // Done to Done is a no-op and is allowed even when blocked.
        assert!(check_done_transition(Status::Done, Status::Done, blocked).is_ok());
        // Leaving Done or moving between open states never consults dependencies.
        let fail = || -> Result<Vec<i64>, AppError> { panic!("dependencies must not be checked") };
        assert!(check_done_transition(Status::Done, Status::Todo, fail).is_ok());
        assert!(check_done_transition(Status::Todo, Status::InProgress, fail).is_ok());
    }
}
