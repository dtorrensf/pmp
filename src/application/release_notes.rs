// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Release notes: a clean Markdown document built from a version, its
//! compacted summary (when it has one) and the metrics of both.
//!
//! A compacted version deleted its done tasks, so the "changes" of the release
//! come from the frozen snapshot chain while the pending work comes from the
//! live store. Both are merged before computing the [`TaskStats`] shown in the
//! document, so the metrics cover the whole version.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::db::repository::Repository;
use crate::domain::error::AppError;
use crate::domain::snapshot::CompactSnapshot;
use crate::domain::task::{Priority, Status, Task, TaskDependency};
use crate::domain::version::Version;
use crate::domain::version_summary::VersionSummary;

use super::export;
use super::stats::{self, TaskStats};

/// Hard stop for a corrupted summary chain that points back to itself.
const MAX_SUMMARY_CHAIN: usize = 64;

/// Everything the template needs, resolved from the store once.
struct NotesInput {
    project_name: String,
    version: Version,
    summary: Option<VersionSummary>,
    tasks: Vec<Task>,
    stats: TaskStats,
}

/// Renders the release notes Markdown for a version. `summary_id` selects a
/// specific compacted summary; `None` uses the latest one, if any.
pub fn render(
    repo: &dyn Repository,
    version_id: i64,
    summary_id: Option<i64>,
) -> Result<String, AppError> {
    let input = load(repo, version_id, summary_id)?;
    Ok(render_markdown(&input))
}

/// Renders the release notes inside `exports_dir` and returns the written
/// path.
pub fn export(
    repo: &dyn Repository,
    version_id: i64,
    summary_id: Option<i64>,
    exports_dir: &Path,
) -> Result<PathBuf, AppError> {
    let input = load(repo, version_id, summary_id)?;
    let markdown = render_markdown(&input);
    export::write_markdown_export(
        exports_dir,
        &input.version.name,
        |stem| format!("release-notes-{stem}-{}.md", export::unix_timestamp()),
        &markdown,
    )
}

fn load(
    repo: &dyn Repository,
    version_id: i64,
    summary_id: Option<i64>,
) -> Result<NotesInput, AppError> {
    let version = repo.get_version(version_id)?;
    let project = repo.get_project(version.project_id)?;
    let summary = select_summary(repo, version_id, summary_id)?;

    let (frozen, frozen_dependencies) = match &summary {
        Some(summary) => frozen_records(summary)?,
        None => (Vec::new(), Vec::new()),
    };
    let live = repo.list_tasks_by_version(version_id)?;

    let mut tasks = Vec::with_capacity(frozen.len() + live.len());
    let mut seen = HashSet::new();
    for task in frozen.into_iter().chain(live) {
        match task.id {
            Some(id) if !seen.insert(id) => {}
            _ => tasks.push(task),
        }
    }

    let mut edges: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut edge_seen: HashSet<(i64, i64)> = HashSet::new();
    let mut add_edge = |task_id: i64, depends_on_id: i64| {
        if edge_seen.insert((task_id, depends_on_id)) {
            edges.entry(task_id).or_default().push(depends_on_id);
        }
    };
    for dependency in frozen_dependencies {
        add_edge(dependency.task_id, dependency.depends_on_id);
    }
    for task in &tasks {
        let Some(id) = task.id else { continue };
        for dependency in repo.get_dependencies(id)? {
            add_edge(id, dependency);
        }
    }

    let stats = stats::task_stats(&tasks, &edges, stats::today_epoch_day());
    Ok(NotesInput {
        project_name: project.name,
        version,
        summary,
        tasks,
        stats,
    })
}

fn select_summary(
    repo: &dyn Repository,
    version_id: i64,
    summary_id: Option<i64>,
) -> Result<Option<VersionSummary>, AppError> {
    match summary_id {
        Some(summary_id) => {
            let summary = repo.get_version_summary(summary_id)?;
            if summary.version_id != version_id {
                return Err(AppError::NotFound);
            }
            Ok(Some(summary))
        }
        None => Ok(repo.list_version_summaries(version_id)?.into_iter().next()),
    }
}

/// Tasks and dependencies frozen by a summary and its previous summaries.
fn frozen_records(summary: &VersionSummary) -> Result<(Vec<Task>, Vec<TaskDependency>), AppError> {
    let mut tasks = Vec::new();
    let mut dependencies = Vec::new();
    let mut current = Some(summary.clone());
    let mut seen = HashSet::new();
    let mut depth = 0;
    while let Some(summary) = current {
        depth += 1;
        if depth > MAX_SUMMARY_CHAIN {
            return Err(AppError::Validation(
                "summary chain is too deep or cyclic".to_string(),
            ));
        }
        if let Some(id) = summary.id
            && !seen.insert(id)
        {
            return Err(AppError::Validation(
                "summary chain is too deep or cyclic".to_string(),
            ));
        }
        let snapshot: CompactSnapshot = serde_json::from_str(&summary.snapshot_json)
            .map_err(|e| AppError::Validation(format!("snapshot parse error: {e}")))?;
        tasks.extend(snapshot.tasks);
        dependencies.extend(snapshot.dependencies);
        current = snapshot.previous_summary;
    }
    Ok((tasks, dependencies))
}

fn render_markdown(input: &NotesInput) -> String {
    let stats = &input.stats;
    let generated_at = input
        .summary
        .as_ref()
        .map(|summary| summary.generated_at.as_str())
        .unwrap_or(input.version.created_at.as_str());
    let mut out = String::new();

    out.push_str(&format!(
        "# {} {}\n\n",
        input.project_name, input.version.name
    ));
    out.push_str(&format!(
        "> Release notes generated by PMP on {generated_at}.\n"
    ));
    out.push_str(
        "> Paste this document into a GitHub Release; the Changelog entry at the end \
         is ready for CHANGELOG.md.\n\n",
    );

    out.push_str("## Executive summary\n\n");
    match &input.summary {
        Some(summary) => {
            out.push_str(summary.summary.trim());
            out.push('\n');
        }
        None => {
            out.push_str(&auto_summary(stats));
            out.push('\n');
        }
    }
    out.push('\n');

    out.push_str("## Metrics\n\n");
    out.push_str("| Metric | Value |\n| --- | ---: |\n");
    for (label, value) in [
        ("Tasks", stats.total.to_string()),
        ("Completed", stats.tasks.done.to_string()),
        ("In progress", stats.tasks.in_progress.to_string()),
        ("In review", stats.tasks.in_review.to_string()),
        ("Todo", stats.tasks.todo.to_string()),
        ("Completion", format!("{}%", stats.completion_percent)),
        ("Ready to start", stats.ready.to_string()),
        ("Blocked", stats.blocked.to_string()),
        ("High priority", stats.priority.high.to_string()),
        ("Medium priority", stats.priority.medium.to_string()),
        ("Low priority", stats.priority.low.to_string()),
    ] {
        out.push_str(&format!("| {label} | {value} |\n"));
    }
    out.push('\n');

    let done = ordered(&input.tasks)
        .into_iter()
        .filter(|task| task.status == Status::Done)
        .collect::<Vec<_>>();
    out.push_str("## Changes\n\n");
    if done.is_empty() {
        out.push_str("_No completed changes yet._\n\n");
    } else {
        for task in &done {
            out.push_str(&format!(
                "- **{}** — {} priority, completed {}\n",
                one_line(&task.name),
                priority_label(task.priority),
                task.completed_at.as_deref().unwrap_or("-"),
            ));
        }
        out.push('\n');
    }

    let pending = ordered(&input.tasks)
        .into_iter()
        .filter(|task| task.status != Status::Done)
        .collect::<Vec<_>>();
    if !pending.is_empty() {
        out.push_str("## Remaining work\n\n");
        for task in &pending {
            out.push_str(&format!(
                "- **{}** — {} priority, {}\n",
                one_line(&task.name),
                priority_label(task.priority),
                task.status.as_str(),
            ));
        }
        out.push('\n');
    }

    if !done.is_empty() {
        let date = generated_at.get(..10).unwrap_or(generated_at);
        out.push_str("## Changelog entry\n\n```markdown\n");
        out.push_str(&format!(
            "## [{}] - {date}\n\n### Completed\n\n",
            input.version.name
        ));
        for task in &done {
            out.push_str(&format!("- {}\n", one_line(&task.name)));
        }
        out.push_str("```\n");
    }

    out
}

/// Done tasks first, then the rest. Within a group, higher priority comes
/// first and ties keep the lowest id, so the document is reproducible.
fn ordered(tasks: &[Task]) -> Vec<&Task> {
    let mut rows: Vec<&Task> = tasks.iter().collect();
    rows.sort_by(|left, right| {
        (left.status != Status::Done)
            .cmp(&(right.status != Status::Done))
            .then_with(|| i64::from(right.priority).cmp(&i64::from(left.priority)))
            .then_with(|| left.id.cmp(&right.id))
    });
    rows
}

fn auto_summary(stats: &TaskStats) -> String {
    if stats.total == 0 {
        return "No tasks recorded for this version yet.".to_string();
    }
    let remaining = stats.total - stats.tasks.done;
    let mut summary = format!(
        "{} of {} tasks completed ({}%).",
        stats.tasks.done, stats.total, stats.completion_percent
    );
    match remaining {
        0 => {}
        1 => summary.push_str(" 1 task remains."),
        n => summary.push_str(&format!(" {n} tasks remain.")),
    }
    summary
}

fn priority_label(priority: Priority) -> &'static str {
    match priority {
        Priority::Low => "low",
        Priority::Medium => "medium",
        Priority::High => "high",
    }
}

/// Keeps a task name on one line so a bullet stays a single Markdown line.
fn one_line(value: &str) -> String {
    value.replace(['\n', '\r'], " ").trim().to_string()
}

#[cfg(test)]
mod tests {
    use crate::db::repository::{
        ProjectRepository, RepositoryPolicy, SummaryRepository, TaskRepository, VersionRepository,
    };
    use crate::db::stub::StubRepository;
    use crate::domain::task::{Priority, Status};
    use crate::domain::version::VersionStatus;

    use super::{export, render};

    struct Fixture {
        repo: StubRepository,
        project_id: i64,
        version_id: i64,
        summary_id: i64,
    }

    fn fixture() -> Fixture {
        let repo = StubRepository::default();
        let project_id = repo.create_project("PMP", "", None).unwrap().id.unwrap();
        let version_id = repo
            .create_version(project_id, "1.0.0", "")
            .unwrap()
            .id
            .unwrap();
        repo.update_version(version_id, "1.0.0", "", VersionStatus::Open)
            .unwrap();
        let acp = repo
            .create_task(
                project_id,
                version_id,
                "ACP client",
                "",
                Status::Todo,
                Priority::High,
            )
            .unwrap();
        let statistics = repo
            .create_task(
                project_id,
                version_id,
                "MCP statistics",
                "",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap();
        repo.update_task_status(acp.id.unwrap(), Status::Done)
            .unwrap();
        repo.update_task_status(statistics.id.unwrap(), Status::Done)
            .unwrap();
        repo.create_task(
            project_id,
            version_id,
            "Release notes",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();
        let snapshot = repo.build_compact_snapshot(version_id).unwrap();
        let summary = repo
            .create_version_summary(
                version_id,
                "PMP 1.0.0 turns the terminal into an agent workspace.",
                &snapshot,
            )
            .unwrap();
        Fixture {
            repo,
            project_id,
            version_id,
            summary_id: summary.id.unwrap(),
        }
    }

    #[test]
    fn markdown_includes_summary_metrics_and_changes() {
        let f = fixture();
        let markdown = render(&f.repo, f.version_id, None).unwrap();

        assert!(markdown.starts_with("# PMP 1.0.0\n"));
        assert!(markdown.contains("## Executive summary"));
        assert!(markdown.contains("PMP 1.0.0 turns the terminal into an agent workspace."));
        assert!(markdown.contains("| Tasks | 3 |"));
        assert!(markdown.contains("| Completed | 2 |"));
        assert!(markdown.contains("| Completion | 67% |"));
        assert!(markdown.contains("## Changes"));
        assert!(markdown.contains("- **ACP client** — high priority, completed "));
        assert!(markdown.contains("- **MCP statistics** — medium priority, completed "));
        assert!(markdown.contains("## Remaining work"));
        assert!(markdown.contains("- **Release notes** — low priority, todo"));
        assert!(markdown.contains("## Changelog entry"));
        assert!(markdown.contains("### Completed\n\n- ACP client\n- MCP statistics\n"));
    }

    #[test]
    fn frozen_tasks_from_every_summary_of_the_chain_are_included() {
        let f = fixture();
        // A second round: freeze one more done task, which embeds the first
        // summary as previous_summary.
        let late = f
            .repo
            .create_task(
                f.project_id,
                f.version_id,
                "Headless runs",
                "",
                Status::Done,
                Priority::High,
            )
            .unwrap();
        f.repo
            .update_task_status(late.id.unwrap(), Status::Done)
            .unwrap();
        let snapshot = f.repo.build_compact_snapshot(f.version_id).unwrap();
        let latest = f
            .repo
            .compact_version(f.version_id, "Second summary", &snapshot)
            .unwrap();

        let markdown = render(&f.repo, f.version_id, Some(latest.id.unwrap())).unwrap();
        assert!(markdown.contains("Second summary"));
        assert!(markdown.contains("ACP client"));
        assert!(markdown.contains("MCP statistics"));
        assert!(markdown.contains("Headless runs"));
        assert!(markdown.contains("| Completed | 3 |"));
    }

    #[test]
    fn without_a_summary_the_document_uses_live_tasks_and_an_auto_summary() {
        let repo = StubRepository::default();
        let project_id = repo.create_project("PMP", "", None).unwrap().id.unwrap();
        let version_id = repo
            .create_version(project_id, "2.0.0", "")
            .unwrap()
            .id
            .unwrap();
        repo.create_task(
            project_id,
            version_id,
            "One",
            "",
            Status::Done,
            Priority::Low,
        )
        .unwrap();
        repo.create_task(
            project_id,
            version_id,
            "Two",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap();

        let markdown = render(&repo, version_id, None).unwrap();
        assert!(markdown.contains("1 of 2 tasks completed (50%). 1 task remains."));
        assert!(markdown.contains("- **One** — low priority, completed "));
        assert!(markdown.contains("- **Two** — low priority, todo"));
    }

    #[test]
    fn an_explicit_summary_must_belong_to_the_version() {
        let f = fixture();
        let other = f
            .repo
            .create_version(f.project_id, "0.9.0", "")
            .unwrap()
            .id
            .unwrap();
        assert!(matches!(
            render(&f.repo, other, Some(f.summary_id)),
            Err(crate::domain::error::AppError::NotFound)
        ));
        assert!(render(&f.repo, f.version_id, Some(f.summary_id)).is_ok());
    }

    #[test]
    fn a_missing_version_or_summary_is_not_found() {
        let f = fixture();
        assert!(matches!(
            render(&f.repo, 999, None),
            Err(crate::domain::error::AppError::NotFound)
        ));
        assert!(matches!(
            render(&f.repo, f.version_id, Some(999)),
            Err(crate::domain::error::AppError::NotFound)
        ));
    }

    #[test]
    fn export_writes_a_markdown_file_inside_the_exports_dir() {
        let f = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = export(&f.repo, f.version_id, None, dir.path()).unwrap();
        assert_eq!(
            path.parent().unwrap().canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("release-notes-1-0-0-"), "{name}");
        assert!(name.ends_with(".md"), "{name}");
        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written, render(&f.repo, f.version_id, None).unwrap());
    }

    #[test]
    fn export_with_malicious_version_name_stays_inside_exports_dir() {
        let f = fixture();
        f.repo
            .update_version(
                f.version_id,
                "../../../.config/evil notes",
                "",
                VersionStatus::Open,
            )
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = export(&f.repo, f.version_id, None, dir.path()).unwrap();
        let base = dir.path().canonicalize().unwrap();
        assert_eq!(path.parent().unwrap().canonicalize().unwrap(), base);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("release-notes-config-evil-notes-"),
            "{name}"
        );
        assert!(!name.contains(".."), "{name}");
        assert!(!name.contains('/'), "{name}");
    }

    #[test]
    fn snapshot_matches_the_release_notes_template() {
        let f = fixture();
        let markdown = render(&f.repo, f.version_id, None).unwrap();
        insta::with_settings!({
            filters => vec![
                (r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}", "[timestamp]"),
                (r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z", "[timestamp]"),
                (r"\d{4}-\d{2}-\d{2}", "[date]"),
            ]
        }, {
            insta::assert_snapshot!(markdown);
        });
    }
}
