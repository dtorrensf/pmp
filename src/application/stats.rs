// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Aggregate metrics of a project or a version: counts by status and
//! priority, completion, readiness, dependency bottlenecks and recent
//! completion activity.
//!
//! The same calculations feed the TUI dashboards and the MCP tools
//! `get_project_stats` / `get_version_stats`, so a client and the terminal
//! never disagree about progress.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::db::repository::Repository;
use crate::domain::error::AppError;
use crate::domain::task::{Priority, Status, Task};

/// Number of days covered by [`RecentActivity`] and the dashboard sparkline.
pub const ACTIVITY_DAYS: usize = 14;

/// Bottlenecks returned when the caller does not ask for a different number.
pub const DEFAULT_BOTTLENECKS: usize = 5;

/// Largest number of bottlenecks one call returns.
pub const MAX_BOTTLENECKS: usize = 20;

const SECONDS_PER_DAY: i64 = 86_400;

/// `done` out of `total` as a whole percentage, rounded. `0` when `total` is `0`.
pub fn percent(done: u64, total: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    (done as f64 / total as f64 * 100.0).round() as u64
}

/// Returns the completion percentage for a slice of tasks.
///
/// The percentage is calculated as `done / total * 100` and rounded to the
/// nearest integer. If there are no tasks, `0` is returned.
pub fn completion_percentage(tasks: &[Task]) -> u64 {
    let done = tasks
        .iter()
        .filter(|task| task.status == Status::Done)
        .count() as u64;
    percent(done, tasks.len() as u64)
}

/// Days elapsed since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The day, counted from 1970-01-01, of a `YYYY-MM-DD[ HH:MM:SS]` timestamp.
pub fn epoch_day_of(timestamp: &str) -> Option<i64> {
    let date = timestamp.get(..10)?;
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

/// The current UTC day, counted from 1970-01-01.
pub fn today_epoch_day() -> i64 {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0);
    seconds.div_euclid(SECONDS_PER_DAY)
}

/// Tasks completed on each of the last [`ACTIVITY_DAYS`] days, oldest first:
/// the last entry is `today`. Tasks finished before the window, or with an
/// unreadable completion date, are not counted.
pub fn completions_per_day(tasks: &[Task], today: i64) -> [u64; ACTIVITY_DAYS] {
    let mut counts = [0u64; ACTIVITY_DAYS];
    for task in tasks.iter().filter(|task| task.status == Status::Done) {
        let Some(day) = task.completed_at.as_deref().and_then(epoch_day_of) else {
            continue;
        };
        let age = today - day;
        if (0..ACTIVITY_DAYS as i64).contains(&age) {
            counts[ACTIVITY_DAYS - 1 - age as usize] += 1;
        }
    }
    counts
}

/// Tasks per status, the same shape the MCP tools already use.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct StatusCounts {
    pub todo: u32,
    pub in_progress: u32,
    pub in_review: u32,
    pub done: u32,
}

impl StatusCounts {
    /// Every task, whatever its status.
    pub fn total(self) -> u32 {
        self.todo + self.in_progress + self.in_review + self.done
    }

    fn add(&mut self, status: Status) {
        match status {
            Status::Todo => self.todo += 1,
            Status::InProgress => self.in_progress += 1,
            Status::InReview => self.in_review += 1,
            Status::Done => self.done += 1,
        }
    }
}

/// Tasks per priority.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct PriorityCounts {
    pub low: u32,
    pub medium: u32,
    pub high: u32,
}

impl PriorityCounts {
    fn add(&mut self, priority: Priority) {
        match priority {
            Priority::Low => self.low += 1,
            Priority::Medium => self.medium += 1,
            Priority::High => self.high += 1,
        }
    }
}

/// A pending task that many others wait for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Bottleneck {
    pub task_id: i64,
    pub name: String,
    pub status: Status,
    pub priority: Priority,
    /// Tasks that depend on this one, done or not.
    pub dependents: u32,
}

/// Completions of the last [`ACTIVITY_DAYS`] days, oldest first. The last
/// entry is today (UTC).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct RecentActivity {
    pub days: u32,
    pub completions: Vec<u32>,
    /// Latest `completed_at` among the done tasks, if any.
    pub last_completed_at: Option<String>,
}

/// Metrics shared by projects and versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct TaskStats {
    /// Tasks per status; `tasks.total()` is the total.
    pub tasks: StatusCounts,
    pub total: u32,
    /// Done out of total, rounded to a whole percentage.
    pub completion_percent: u64,
    pub priority: PriorityCounts,
    /// Todo tasks whose dependencies are all done.
    pub ready: u32,
    /// Todo tasks waiting for at least one dependency. `ready + blocked` is
    /// the number of todo tasks.
    pub blocked: u32,
    /// Pending tasks with dependents, most dependents first.
    pub bottlenecks: Vec<Bottleneck>,
    pub recent_activity: RecentActivity,
}

/// Metrics of a whole project, across all its versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ProjectStats {
    pub project_id: i64,
    pub versions: u32,
    pub stats: TaskStats,
}

/// Metrics of one version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct VersionStats {
    pub project_id: i64,
    pub version_id: i64,
    pub stats: TaskStats,
}

/// Metrics of every task of a project.
pub fn project_stats(repo: &dyn Repository, project_id: i64) -> Result<ProjectStats, AppError> {
    repo.get_project(project_id)?;
    let versions = repo.list_versions_by_project(project_id)?;
    let tasks = repo.list_tasks_by_project(project_id)?;
    let edges = dependency_edges(repo, &tasks)?;
    Ok(ProjectStats {
        project_id,
        versions: versions.len() as u32,
        stats: compute(&tasks, &edges, today_epoch_day(), DEFAULT_BOTTLENECKS),
    })
}

/// Metrics of the tasks of one version.
pub fn version_stats(repo: &dyn Repository, version_id: i64) -> Result<VersionStats, AppError> {
    let version = repo.get_version(version_id)?;
    let tasks = repo.list_tasks_by_version(version_id)?;
    let edges = dependency_edges(repo, &tasks)?;
    Ok(VersionStats {
        project_id: version.project_id,
        version_id,
        stats: compute(&tasks, &edges, today_epoch_day(), DEFAULT_BOTTLENECKS),
    })
}

/// Reads the dependencies of `tasks`, keyed by task id. Dependencies live
/// inside one version, so the map covers every edge that can affect a metric.
fn dependency_edges(
    repo: &dyn Repository,
    tasks: &[Task],
) -> Result<HashMap<i64, Vec<i64>>, AppError> {
    let mut edges = HashMap::with_capacity(tasks.len());
    for id in tasks.iter().filter_map(|task| task.id) {
        edges.insert(id, repo.get_dependencies(id)?);
    }
    Ok(edges)
}

/// Metrics of an arbitrary set of tasks and its dependency edges (`task id ->
/// ids it depends on`), with the default bottleneck limit. `today` is a day
/// counted from 1970-01-01, passed in so the activity window is testable.
///
/// Used by release notes, which need the metrics of a version that already
/// froze part of its work into a compacted summary.
pub(crate) fn task_stats(tasks: &[Task], edges: &HashMap<i64, Vec<i64>>, today: i64) -> TaskStats {
    compute(tasks, edges, today, DEFAULT_BOTTLENECKS)
}

/// Computes the metrics of `tasks` given their dependency edges (`task id ->
/// ids it depends on`). `today` is a day counted from 1970-01-01, passed in so
/// the activity window is testable.
fn compute(
    tasks: &[Task],
    edges: &HashMap<i64, Vec<i64>>,
    today: i64,
    bottleneck_limit: usize,
) -> TaskStats {
    let statuses: HashMap<i64, Status> = tasks
        .iter()
        .filter_map(|task| task.id.map(|id| (id, task.status)))
        .collect();

    let mut counts = StatusCounts::default();
    let mut priority = PriorityCounts::default();
    let mut dependents: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut blocked: HashSet<i64> = HashSet::new();

    for task in tasks {
        counts.add(task.status);
        priority.add(task.priority);
        let Some(id) = task.id else { continue };
        for dependency in edges.get(&id).into_iter().flatten() {
            dependents.entry(*dependency).or_default().push(id);
            if statuses.get(dependency) != Some(&Status::Done) {
                blocked.insert(id);
            }
        }
    }

    let ready = tasks
        .iter()
        .filter(|task| task.status == Status::Todo && !is_blocked(task, &blocked))
        .count() as u32;
    let blocked_todo = tasks
        .iter()
        .filter(|task| task.status == Status::Todo && is_blocked(task, &blocked))
        .count() as u32;

    TaskStats {
        tasks: counts,
        total: counts.total(),
        completion_percent: percent(counts.done as u64, counts.total() as u64),
        priority,
        ready,
        blocked: blocked_todo,
        bottlenecks: bottlenecks(tasks, &dependents, bottleneck_limit),
        recent_activity: RecentActivity {
            days: ACTIVITY_DAYS as u32,
            completions: completions_per_day(tasks, today)
                .iter()
                .map(|&count| count as u32)
                .collect(),
            last_completed_at: tasks
                .iter()
                .filter(|task| task.status == Status::Done)
                .filter_map(|task| task.completed_at.as_deref())
                .max()
                .map(str::to_string),
        },
    }
}

fn is_blocked(task: &Task, blocked: &HashSet<i64>) -> bool {
    task.id.is_some_and(|id| blocked.contains(&id))
}

/// Pending tasks with dependents, most dependents first. Ties break by higher
/// priority and then lower id, so the order is stable.
fn bottlenecks(
    tasks: &[Task],
    dependents: &HashMap<i64, Vec<i64>>,
    limit: usize,
) -> Vec<Bottleneck> {
    let mut rows: Vec<Bottleneck> = tasks
        .iter()
        .filter(|task| task.status != Status::Done)
        .filter_map(|task| {
            let id = task.id?;
            let count = dependents.get(&id).map_or(0, Vec::len);
            (count > 0).then(|| Bottleneck {
                task_id: id,
                name: task.name.clone(),
                status: task.status,
                priority: task.priority,
                dependents: count as u32,
            })
        })
        .collect();
    rows.sort_by(|left, right| {
        right
            .dependents
            .cmp(&left.dependents)
            .then_with(|| i64::from(right.priority).cmp(&i64::from(left.priority)))
            .then_with(|| left.task_id.cmp(&right.task_id))
    });
    rows.truncate(limit.min(MAX_BOTTLENECKS));
    rows
}

#[cfg(test)]
mod tests {
    use crate::db::repository::{
        DependencyRepository, ProjectRepository, RepositoryPolicy, TaskRepository,
    };
    use crate::db::stub::StubRepository;
    use crate::domain::task::{Priority, Status};

    use super::*;

    fn task(id: i64, status: Status, priority: Priority, completed_at: Option<&str>) -> Task {
        Task {
            id: Some(id),
            project_id: 1,
            version_id: 1,
            name: format!("T{id}"),
            description: String::new(),
            status,
            priority,
            created_at: "2026-01-01 00:00:00".into(),
            completed_at: completed_at.map(str::to_string),
        }
    }

    fn edges(pairs: &[(i64, i64)]) -> HashMap<i64, Vec<i64>> {
        let mut edges: HashMap<i64, Vec<i64>> = HashMap::new();
        for (task, depends_on) in pairs {
            edges.entry(*task).or_default().push(*depends_on);
        }
        edges
    }

    #[test]
    fn empty_task_list_is_zero_percent() {
        assert_eq!(completion_percentage(&[]), 0);
    }

    #[test]
    fn one_done_out_of_three_is_thirty_three_percent() {
        let tasks = vec![
            task(1, Status::Todo, Priority::Low, None),
            task(2, Status::Todo, Priority::Low, None),
            task(3, Status::Done, Priority::Low, Some("2026-11-15 09:00:00")),
        ];
        assert_eq!(completion_percentage(&tasks), 33);
    }

    #[test]
    fn percent_rounds_and_handles_zero_total() {
        assert_eq!(percent(0, 0), 0);
        assert_eq!(percent(1, 3), 33);
        assert_eq!(percent(2, 3), 67);
        assert_eq!(percent(3, 3), 100);
    }

    #[test]
    fn epoch_day_matches_known_dates() {
        assert_eq!(epoch_day_of("1970-01-01 00:00:00"), Some(0));
        assert_eq!(epoch_day_of("2000-03-01"), Some(11_017));
        assert_eq!(epoch_day_of("2026-11-15 20:53:49"), Some(20_772));
    }

    #[test]
    fn epoch_day_rejects_malformed_timestamps() {
        assert_eq!(epoch_day_of("now"), None);
        assert_eq!(epoch_day_of("2026-13-01"), None);
        assert_eq!(epoch_day_of("2026-11"), None);
        assert_eq!(epoch_day_of(""), None);
    }

    #[test]
    fn today_is_the_last_bucket_and_older_days_come_first() {
        let today = 20_772;
        let tasks = [
            task(1, Status::Done, Priority::Low, Some("2026-11-15 08:00:00")),
            task(2, Status::Done, Priority::Low, Some("2026-11-15 09:00:00")),
            task(3, Status::Done, Priority::Low, Some("2026-11-14 09:00:00")),
            task(4, Status::Done, Priority::Low, Some("2026-11-02 09:00:00")),
        ];
        let counts = completions_per_day(&tasks, today);
        assert_eq!(counts[ACTIVITY_DAYS - 1], 2);
        assert_eq!(counts[ACTIVITY_DAYS - 2], 1);
        assert_eq!(counts[0], 1);
        assert_eq!(counts.iter().sum::<u64>(), 4);
    }

    #[test]
    fn tasks_outside_the_window_or_not_done_are_ignored() {
        let today = 20_772;
        let tasks = [
            task(1, Status::Done, Priority::Low, Some("2026-11-01 09:00:00")),
            task(2, Status::Done, Priority::Low, None),
            task(3, Status::Todo, Priority::Low, Some("2026-11-15 09:00:00")),
        ];
        let counts = completions_per_day(&tasks, today);
        assert_eq!(counts.iter().sum::<u64>(), 0);
    }

    #[test]
    fn counts_cover_status_priority_and_completion() {
        let tasks = [
            task(1, Status::Todo, Priority::High, None),
            task(2, Status::InProgress, Priority::Medium, None),
            task(3, Status::Done, Priority::Low, Some("2026-11-15 09:00:00")),
            task(4, Status::Done, Priority::High, Some("2026-11-14 09:00:00")),
        ];
        let stats = compute(&tasks, &HashMap::new(), 20_772, DEFAULT_BOTTLENECKS);
        assert_eq!(
            stats.tasks,
            StatusCounts {
                todo: 1,
                in_progress: 1,
                in_review: 0,
                done: 2
            }
        );
        assert_eq!(stats.total, 4);
        assert_eq!(stats.completion_percent, 50);
        assert_eq!(
            stats.priority,
            PriorityCounts {
                low: 1,
                medium: 1,
                high: 2
            }
        );
        assert_eq!(stats.ready, 1);
        assert_eq!(stats.blocked, 0);
        assert_eq!(stats.recent_activity.days, ACTIVITY_DAYS as u32);
        assert_eq!(stats.recent_activity.completions[ACTIVITY_DAYS - 1], 1);
        assert_eq!(stats.recent_activity.completions[ACTIVITY_DAYS - 2], 1);
        assert_eq!(
            stats.recent_activity.last_completed_at.as_deref(),
            Some("2026-11-15 09:00:00")
        );
    }

    #[test]
    fn readiness_splits_todo_tasks_by_their_blockers() {
        // 4 depends on 1 (done) -> ready; 5 depends on 2 (todo) -> blocked.
        let tasks = [
            task(1, Status::Done, Priority::Low, Some("2026-11-15 09:00:00")),
            task(2, Status::Todo, Priority::High, None),
            task(4, Status::Todo, Priority::Medium, None),
            task(5, Status::Todo, Priority::High, None),
        ];
        let edges = edges(&[(4, 1), (5, 2)]);
        let stats = compute(&tasks, &edges, 20_772, DEFAULT_BOTTLENECKS);
        assert_eq!(stats.ready, 2, "task 2 and 4 are ready");
        assert_eq!(stats.blocked, 1, "task 5 waits for task 2");
        assert_eq!(stats.ready + stats.blocked, stats.tasks.todo);
    }

    #[test]
    fn bottlenecks_skip_done_tasks_and_rank_by_dependents_then_priority() {
        let tasks = [
            task(1, Status::Todo, Priority::Low, None),
            task(2, Status::InProgress, Priority::High, None),
            task(3, Status::Todo, Priority::Medium, None),
            task(4, Status::Done, Priority::Low, Some("2026-11-15 09:00:00")),
            task(5, Status::Todo, Priority::Low, None),
        ];
        // 1 is waited on by 3 and 5; 2 by 5; 3 by 5; 4 by 5.
        let edges = edges(&[(3, 1), (5, 1), (5, 2), (5, 3), (5, 4)]);
        let stats = compute(&tasks, &edges, 20_772, DEFAULT_BOTTLENECKS);
        let ranked: Vec<(i64, u32)> = stats
            .bottlenecks
            .iter()
            .map(|row| (row.task_id, row.dependents))
            .collect();
        assert_eq!(ranked, vec![(1, 2), (2, 1), (3, 1)]);
        assert!(
            stats.bottlenecks.iter().all(|row| row.task_id != 4),
            "done tasks are not bottlenecks"
        );
    }

    #[test]
    fn bottlenecks_are_bounded_and_ties_break_by_priority() {
        let tasks = [
            task(1, Status::Todo, Priority::Low, None),
            task(2, Status::Todo, Priority::High, None),
            task(3, Status::Todo, Priority::Medium, None),
        ];
        let edges = edges(&[(3, 1), (3, 2)]);
        let stats = compute(&tasks, &edges, 20_772, 1);
        assert_eq!(stats.bottlenecks.len(), 1);
        assert_eq!(stats.bottlenecks[0].task_id, 2, "higher priority wins ties");
    }

    #[test]
    fn project_and_version_stats_share_the_same_metrics() {
        let repo = StubRepository::default();
        let project = repo.create_project("Alpha", "", None).unwrap();
        let project_id = project.id.unwrap();
        let version_id = repo.default_version_id(project_id).unwrap();
        let done = repo
            .create_task(
                project_id,
                version_id,
                "Done",
                "",
                Status::Todo,
                Priority::High,
            )
            .unwrap();
        let ready = repo
            .create_task(
                project_id,
                version_id,
                "Ready",
                "",
                Status::Todo,
                Priority::Low,
            )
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
            .unwrap();
        repo.update_task_status(done.id.unwrap(), Status::Done)
            .unwrap();
        repo.add_dependency(blocked.id.unwrap(), ready.id.unwrap())
            .unwrap();

        let by_project = project_stats(&repo, project_id).unwrap();
        let by_version = version_stats(&repo, version_id).unwrap();
        assert_eq!(by_project.project_id, project_id);
        assert_eq!(by_project.versions, 1);
        assert_eq!(by_version.project_id, project_id);
        assert_eq!(by_version.version_id, version_id);
        assert_eq!(by_project.stats, by_version.stats);
        assert_eq!(by_version.stats.tasks.todo, 2);
        assert_eq!(by_version.stats.tasks.done, 1);
        assert_eq!(by_version.stats.ready, 1, "the done dependency unblocks it");
        assert_eq!(by_version.stats.blocked, 1);
        assert_eq!(by_version.stats.bottlenecks[0].task_id, ready.id.unwrap());
    }
}
