// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Markdown export of a version summary, shared by the MCP tool and the TUI.
//!
//! The generated document is self-contained: prose, Mermaid pie charts for
//! status and priority, a dependency flowchart (when small enough) and a task
//! table plus per-task notes, all derived from the frozen `CompactSnapshot`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::db::repository::Repository;
use crate::domain::error::AppError;
use crate::domain::snapshot::CompactSnapshot;
use crate::domain::task::{Priority, Status};
use crate::domain::version_summary::VersionSummary;

const MAX_FLOWCHART_TASKS: usize = 20;

/// Maximum length of the version-name portion of an export file name.
const MAX_EXPORT_STEM_LEN: usize = 80;

/// Writes the Markdown export for `summary_id` inside `exports_dir` and returns
/// the path written. The destination is always chosen by the caller from the
/// resolved paths: clients cannot ask for an arbitrary path.
pub fn export_version_summary_markdown(
    repo: &dyn Repository,
    summary_id: i64,
    exports_dir: &Path,
) -> Result<PathBuf, AppError> {
    let summary = repo.get_version_summary(summary_id)?;
    let snapshot: CompactSnapshot = serde_json::from_str(&summary.snapshot_json)
        .map_err(|e| AppError::Validation(format!("snapshot parse error: {e}")))?;
    let version = repo.get_version(summary.version_id)?;
    let project = repo.get_project(version.project_id)?;

    let markdown = render_markdown(&project.name, &version.name, &summary, &snapshot);
    write_markdown_export(
        exports_dir,
        &version.name,
        |stem| summary_file_name(stem, summary_id),
        &markdown,
    )
}

/// Writes a Markdown document inside `exports_dir` and returns its normalized
/// path. The caller provides only the file-name convention; sanitization,
/// confinement to the exports directory and writing stay centralized here.
pub(crate) fn write_markdown_export(
    exports_dir: &Path,
    version_name: &str,
    file_name: impl FnOnce(&str) -> String,
    markdown: &str,
) -> Result<PathBuf, AppError> {
    let base = prepare_exports_dir(exports_dir)?;
    let stem = sanitize_file_component(version_name);
    let target = base.join(file_name(&stem));
    ensure_within_dir(&base, &target)?;
    write_export_file(&target, markdown)
        .map_err(|e| AppError::Validation(format!("cannot write export file: {e}")))?;
    Ok(client_path(target))
}

/// Writes an export without following a symlink at the final path component.
fn write_export_file(target: &Path, markdown: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;

        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(target)?;
        file.write_all(markdown.as_bytes())
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

        // Open the reparse point itself instead of traversing its target.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(target)?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing to write export through a symbolic link",
            ));
        }
        file.set_len(0)?;
        file.write_all(markdown.as_bytes())
    }

    #[cfg(not(any(unix, windows)))]
    {
        // Exclusive creation is atomic and refuses existing symlinks.
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)?;
        file.write_all(markdown.as_bytes())
    }
}

/// Returns `path` without the Windows verbatim prefix that `canonicalize`
/// adds, so clients receive a usable path. A no-op on other platforms.
pub(crate) fn client_path(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        strip_windows_verbatim_prefix(&path)
    }
    #[cfg(not(windows))]
    {
        path
    }
}

#[cfg(windows)]
fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let text = path.as_os_str().to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

/// Creates `dir` when needed and resolves it, so every export path is checked
/// against a canonical base.
pub(crate) fn prepare_exports_dir(dir: &Path) -> Result<PathBuf, AppError> {
    std::fs::create_dir_all(dir)
        .map_err(|e| AppError::Validation(format!("cannot create export directory: {e}")))?;
    dir.canonicalize()
        .map_err(|e| AppError::Validation(format!("cannot resolve export directory: {e}")))
}

/// Builds the version-summary export file name. The stem is already
/// sanitized, so the result never contains separators or `..`.
fn summary_file_name(stem: &str, summary_id: i64) -> String {
    format!("{stem}-{summary_id}-{}.md", unix_timestamp())
}

/// Seconds since the Unix epoch, used to keep export file names unique.
pub(crate) fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Turns an arbitrary version name into a safe single path component.
pub(crate) fn sanitize_file_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len().min(MAX_EXPORT_STEM_LEN));
    let mut last_separator = false;
    for ch in value.chars() {
        if out.len() >= MAX_EXPORT_STEM_LEN {
            break;
        }
        let mapped = if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            ch
        } else {
            '-'
        };
        if mapped == '-' {
            if last_separator {
                continue;
            }
            last_separator = true;
        } else {
            last_separator = false;
        }
        out.push(mapped);
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() {
        "version".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Rejects `target` when its parent resolves outside the canonical `base`.
pub(crate) fn ensure_within_dir(base: &Path, target: &Path) -> Result<(), AppError> {
    let parent = target.parent().unwrap_or(base);
    let parent = parent
        .canonicalize()
        .map_err(|e| AppError::Validation(format!("cannot resolve export path: {e}")))?;
    if !parent.starts_with(base) {
        return Err(AppError::Validation(
            "export path escapes the exports directory".to_string(),
        ));
    }
    Ok(())
}

fn render_markdown(
    project_name: &str,
    version_name: &str,
    summary: &VersionSummary,
    snapshot: &CompactSnapshot,
) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {project_name} — {version_name}\n\n"));
    out.push_str(&format!("Generated at: {}\n\n", summary.generated_at));

    out.push_str("## Summary\n\n");
    out.push_str(&summary.summary);
    out.push_str("\n\n");

    out.push_str("```mermaid\npie title Tasks by status\n");
    out.push_str(&format!(
        "    \"todo\" : {}\n",
        snapshot.count_status(Status::Todo)
    ));
    out.push_str(&format!(
        "    \"in_progress\" : {}\n",
        snapshot.count_status(Status::InProgress)
    ));
    out.push_str(&format!(
        "    \"in_review\" : {}\n",
        snapshot.count_status(Status::InReview)
    ));
    out.push_str(&format!(
        "    \"done\" : {}\n",
        snapshot.count_status(Status::Done)
    ));
    out.push_str("```\n\n");

    out.push_str("```mermaid\npie title Tasks by priority\n");
    out.push_str(&format!(
        "    \"Low\" : {}\n",
        snapshot.count_priority(Priority::Low)
    ));
    out.push_str(&format!(
        "    \"Medium\" : {}\n",
        snapshot.count_priority(Priority::Medium)
    ));
    out.push_str(&format!(
        "    \"High\" : {}\n",
        snapshot.count_priority(Priority::High)
    ));
    out.push_str("```\n\n");

    if snapshot.tasks.len() <= MAX_FLOWCHART_TASKS {
        out.push_str("```mermaid\nflowchart LR\n");
        for task in &snapshot.tasks {
            if let Some(id) = task.id {
                out.push_str(&format!("    t{id}[\"{}\"]\n", escape_mermaid(&task.name)));
            }
        }
        for dep in &snapshot.dependencies {
            out.push_str(&format!(
                "    t{} --> t{}\n",
                dep.task_id, dep.depends_on_id
            ));
        }
        out.push_str("```\n\n");
    } else {
        out.push_str(&format!(
            "> Dependency flowchart omitted: more than {MAX_FLOWCHART_TASKS} tasks.\n\n"
        ));
    }

    out.push_str("## Tasks\n\n");
    out.push_str("| Name | Status | Priority | Created | Completed |\n");
    out.push_str("| --- | --- | --- | --- | --- |\n");
    for task in &snapshot.tasks {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            task.name,
            task.status.as_str(),
            task.priority.label(),
            task.created_at,
            task.completed_at.as_deref().unwrap_or("-"),
        ));
    }
    out.push('\n');

    out.push_str("## Notes\n\n");
    for task in &snapshot.tasks {
        let Some(task_id) = task.id else { continue };
        let notes: Vec<_> = snapshot
            .notes
            .iter()
            .filter(|n| n.task_id == task_id)
            .collect();
        if notes.is_empty() {
            continue;
        }
        out.push_str(&format!("### {}\n\n", task.name));
        for note in notes {
            out.push_str(&format!("- {}\n", note.content));
        }
        out.push('\n');
    }

    out
}

fn escape_mermaid(value: &str) -> String {
    value.replace('"', "'")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::repository::*;
    use crate::db::stub::StubRepository;
    use crate::domain::task::{Priority, Status, Task};

    fn compacted(repo: &StubRepository, version_id: i64) -> VersionSummary {
        let snapshot = repo.build_compact_snapshot(version_id).unwrap();
        repo.create_version_summary(version_id, "Prose summary", &snapshot)
            .unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn client_path_strips_the_windows_verbatim_prefix() {
        assert_eq!(
            client_path(PathBuf::from(r"\\?\C:\Users\pmp\exports\notes.md")),
            PathBuf::from(r"C:\Users\pmp\exports\notes.md")
        );
        assert_eq!(
            client_path(PathBuf::from(r"\\?\UNC\server\share\exports\notes.md")),
            PathBuf::from(r"\\server\share\exports\notes.md")
        );
        assert_eq!(
            client_path(PathBuf::from(r"C:\Users\pmp\exports\notes.md")),
            PathBuf::from(r"C:\Users\pmp\exports\notes.md")
        );
    }

    #[test]
    fn export_path_stays_inside_exports_dir() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let stem = sanitize_file_component("v1.0.0");
        let path = base.join(summary_file_name(&stem, 42));
        assert_eq!(path.parent().unwrap(), base);
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("v1-0-0-42-"), "{name}");
        assert!(name.ends_with(".md"), "{name}");
    }

    #[test]
    fn sanitize_file_component_neutralizes_traversal_and_separators() {
        assert_eq!(sanitize_file_component("../../.config/x"), "config-x");
        assert_eq!(sanitize_file_component("..\\..\\windows"), "windows");
        assert_eq!(sanitize_file_component("v1.0.0"), "v1-0-0");
        assert_eq!(sanitize_file_component("/"), "version");
        assert_eq!(sanitize_file_component("  "), "version");
    }

    #[test]
    fn write_markdown_export_sanitizes_the_stem_and_writes_the_document() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_markdown_export(
            dir.path(),
            "../../../.config/evil",
            |stem| format!("notes-{stem}.md"),
            "# Notes\n",
        )
        .unwrap();
        assert_eq!(
            path.parent().unwrap().canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
        assert_eq!(path.file_name().unwrap(), "notes-config-evil.md");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Notes\n");
    }

    #[test]
    fn write_markdown_export_rejects_a_file_name_that_escapes_the_exports_dir() {
        let dir = tempfile::tempdir().unwrap();
        let err = write_markdown_export(dir.path(), "v1", |_| "../escape.md".to_string(), "x")
            .unwrap_err();
        assert!(matches!(err, AppError::Validation(message) if message.contains("escapes")));
    }

    #[cfg(unix)]
    #[test]
    fn write_markdown_export_does_not_follow_a_symlink_at_the_target() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().join("outside.md");
        std::fs::write(&outside, "untouched").unwrap();
        symlink(&outside, dir.path().join("notes.md")).unwrap();

        let err = write_markdown_export(dir.path(), "v1", |_| "notes.md".to_string(), "# Evil\n")
            .unwrap_err();
        assert!(
            matches!(err, AppError::Validation(message) if message.contains("cannot write export file"))
        );
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "untouched");
    }

    #[cfg(unix)]
    #[test]
    fn write_markdown_export_does_not_follow_a_dangling_symlink_at_the_target() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().join("missing.md");
        symlink(&outside, dir.path().join("notes.md")).unwrap();

        let err = write_markdown_export(dir.path(), "v1", |_| "notes.md".to_string(), "# Evil\n")
            .unwrap_err();
        assert!(
            matches!(err, AppError::Validation(message) if message.contains("cannot write export file"))
        );
        assert!(!outside.exists());
    }

    #[test]
    fn write_markdown_export_replaces_an_existing_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("notes.md");
        std::fs::write(&target, "old").unwrap();

        write_markdown_export(dir.path(), "v1", |_| "notes.md".to_string(), "new").unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
    }

    #[test]
    fn ensure_within_dir_rejects_paths_outside_the_exports_dir() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let outside = dir.path().parent().unwrap().join("outside.md");
        let err = ensure_within_dir(&base, &outside).unwrap_err();
        assert!(matches!(err, AppError::Validation(message) if message.contains("escapes")));
        assert!(ensure_within_dir(&base, &base.join("inside.md")).is_ok());
    }

    #[test]
    fn export_with_malicious_version_name_stays_inside_exports_dir() {
        let repo = StubRepository::default();
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo
            .create_version(pid, "../../../.config/evil", "")
            .unwrap()
            .id
            .unwrap();
        repo.create_task(pid, v, "A", "", Status::Done, Priority::High)
            .unwrap();
        let summary = compacted(&repo, v);
        let dir = tempfile::tempdir().unwrap();
        let path = export_version_summary_markdown(&repo, summary.id.unwrap(), dir.path()).unwrap();
        let base = dir.path().canonicalize().unwrap();
        assert_eq!(path.parent().unwrap().canonicalize().unwrap(), base);
        assert!(path.exists());
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(!name.contains(".."), "{name}");
        assert!(!name.contains('/'), "{name}");
    }

    #[test]
    fn render_markdown_includes_prose_and_mermaid_blocks() {
        let repo = StubRepository::default();
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        let a = repo
            .create_task(pid, v, "A", "", Status::Done, Priority::High)
            .unwrap();
        repo.add_task_note(a.id.unwrap(), "a note").unwrap();
        repo.create_task(pid, v, "B", "", Status::Todo, Priority::Low)
            .unwrap();

        let summary = compacted(&repo, v);
        let snapshot: CompactSnapshot = serde_json::from_str(&summary.snapshot_json).unwrap();
        let markdown = render_markdown("P", "v1.0.0", &summary, &snapshot);

        assert!(markdown.contains("# P — v1.0.0"));
        assert!(markdown.contains("## Summary"));
        assert!(markdown.contains("Prose summary"));
        assert!(markdown.contains("pie title Tasks by status"));
        assert!(markdown.contains("pie title Tasks by priority"));
        assert!(markdown.contains("flowchart LR"));
        assert!(markdown.contains("a note"));
    }

    #[test]
    fn render_markdown_omits_flowchart_for_many_tasks() {
        let repo = StubRepository::default();
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        for i in 0..(MAX_FLOWCHART_TASKS + 1) {
            repo.create_task(pid, v, &format!("T{i}"), "", Status::Done, Priority::Low)
                .unwrap();
        }
        let summary = compacted(&repo, v);
        let snapshot: CompactSnapshot = serde_json::from_str(&summary.snapshot_json).unwrap();
        let markdown = render_markdown("P", "v1.0.0", &summary, &snapshot);

        assert!(!markdown.contains("flowchart LR"));
        assert!(markdown.contains("Dependency flowchart omitted"));
    }

    #[test]
    fn render_markdown_pie_counts_match_the_snapshot() {
        let repo = StubRepository::default();
        let pid = repo.create_project("P", "", None).unwrap().id.unwrap();
        let v = repo.create_version(pid, "v1.0.0", "").unwrap().id.unwrap();
        repo.create_task(pid, v, "A", "", Status::Done, Priority::High)
            .unwrap();
        let summary = compacted(&repo, v);
        let mut snapshot: CompactSnapshot = serde_json::from_str(&summary.snapshot_json).unwrap();
        // Compaction freezes only Done tasks; build a mixed snapshot to
        // exercise every status and priority slice of the pie charts.
        let base = snapshot.tasks[0].clone();
        let task = |id: i64, name: &str, status: Status, priority: Priority| Task {
            id: Some(id),
            name: name.to_string(),
            status,
            priority,
            ..base.clone()
        };
        snapshot.tasks = vec![
            task(1, "A", Status::Todo, Priority::High),
            task(2, "B", Status::InProgress, Priority::Low),
            task(3, "C", Status::InReview, Priority::Medium),
            task(4, "D", Status::Done, Priority::High),
            task(5, "E", Status::Done, Priority::High),
        ];
        let markdown = render_markdown("P", "v1.0.0", &summary, &snapshot);

        assert!(markdown.contains("\"todo\" : 1"), "{markdown}");
        assert!(markdown.contains("\"in_progress\" : 1"), "{markdown}");
        assert!(markdown.contains("\"in_review\" : 1"), "{markdown}");
        assert!(markdown.contains("\"done\" : 2"), "{markdown}");
        assert!(markdown.contains("\"Low\" : 1"), "{markdown}");
        assert!(markdown.contains("\"Medium\" : 1"), "{markdown}");
        assert!(markdown.contains("\"High\" : 3"), "{markdown}");
    }
}
