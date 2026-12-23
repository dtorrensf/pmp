// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `pmp doctor`: a one-shot report of the environment PMP runs in.
//!
//! The command answers the questions that usually explain a broken start: where
//! the configuration, the database and the logs live, whether they are
//! writable, what SQLite reports for the shared file and which agent binaries
//! the configured profiles can actually launch. It only reads: it neither
//! migrates the database nor creates logs.
//!
//! The report is assembled into a [`Report`] and rendered separately, so the
//! formatting and the individual statuses are tested without touching the real
//! user directories.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use crate::config::Config;
use crate::logging;
use crate::paths::Paths;
use crate::workspace;

/// Severity of one diagnostic line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Warn,
    Fail,
}

impl Status {
    fn tag(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Fail => "fail",
        }
    }
}

/// One `label: detail` line with its severity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub status: Status,
    pub label: String,
    pub detail: String,
}

impl Check {
    pub fn ok(label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(Status::Ok, label, detail)
    }

    pub fn warn(label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(Status::Warn, label, detail)
    }

    pub fn fail(label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self::new(Status::Fail, label, detail)
    }

    fn new(status: Status, label: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            status,
            label: label.into(),
            detail: detail.into(),
        }
    }
}

/// A titled group of checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub checks: Vec<Check>,
}

impl Section {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            checks: Vec::new(),
        }
    }

    pub fn with(mut self, check: Check) -> Self {
        self.checks.push(check);
        self
    }
}

/// The whole diagnostic, ready to render.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub version: String,
    pub sections: Vec<Section>,
}

impl Report {
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
            sections: Vec::new(),
        }
    }

    pub fn push(&mut self, section: Section) {
        self.sections.push(section);
    }

    /// `(ok, warnings, failures)` across every section.
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut counts = (0, 0, 0);
        for check in self.sections.iter().flat_map(|section| &section.checks) {
            match check.status {
                Status::Ok => counts.0 += 1,
                Status::Warn => counts.1 += 1,
                Status::Fail => counts.2 += 1,
            }
        }
        counts
    }

    pub fn has_failures(&self) -> bool {
        self.counts().2 > 0
    }

    /// Human-readable text: a header, one indented block per section and a
    /// summary. This is the only place that knows the layout.
    pub fn render(&self) -> String {
        let mut out = format!("pmp doctor {}\n", self.version);
        for section in &self.sections {
            out.push_str(&format!("\n{}\n", section.title));
            for check in &section.checks {
                out.push_str(&format!(
                    "  {:<6}{}: {}\n",
                    check.status.tag(),
                    check.label,
                    check.detail
                ));
            }
        }
        let (ok, warn, fail) = self.counts();
        out.push_str(&format!("\nsummary: {ok} ok, {warn} warn, {fail} fail\n"));
        out
    }
}

/// Prints the report and returns the process exit code: `1` when a check
/// failed, `0` otherwise, `2` when even the paths cannot be resolved.
pub fn run(config: &Config) -> i32 {
    let paths = match Paths::discover() {
        Ok(paths) => paths,
        Err(error) => {
            println!("pmp doctor: cannot resolve the PMP directories: {error}");
            return 2;
        }
    };
    let report = report_with(config, &paths);
    print!("{}", report.render());
    if report.has_failures() { 1 } else { 0 }
}

/// Builds the report for an explicit [`Paths`] value. Taking the paths as a
/// parameter keeps the whole collection testable in a sandbox.
pub fn report_with(config: &Config, paths: &Paths) -> Report {
    let mut report = Report::new(env!("CARGO_PKG_VERSION"));
    report.push(environment());
    report.push(configuration(paths));
    report.push(database(config, paths));
    report.push(worktrees(paths));
    report.push(permissions(paths));
    report.push(agents(config));
    report.push(logging(config, paths));
    report
}

fn environment() -> Section {
    Section::new("environment")
        .with(Check::ok("version", env!("CARGO_PKG_VERSION")))
        .with(Check::ok(
            "platform",
            format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        ))
        .with(match std::env::current_exe() {
            Ok(path) => Check::ok("executable", path.display().to_string()),
            Err(error) => Check::warn("executable", format!("cannot resolve: {error}")),
        })
}

fn configuration(paths: &Paths) -> Section {
    let config_file = match &paths.config_file {
        Some(path) if path.is_file() => Check::ok("config", path.display().to_string()),
        Some(path) => Check::warn(
            "config",
            format!("{} (not found; defaults apply)", path.display()),
        ),
        None => Check::warn("config", "no config directory; defaults apply"),
    };
    Section::new("configuration")
        .with(config_file)
        .with(path_check("data", &paths.data_dir))
        .with(path_check("logs", &paths.logs_dir))
        .with(Check::ok("database", paths.db_path.display().to_string()))
        .with(Check::ok(
            "exports",
            paths.exports_dir.display().to_string(),
        ))
        .with(Check::ok(
            "update cache",
            paths.update_check_file.display().to_string(),
        ))
}

fn path_check(label: &str, path: &Path) -> Check {
    if path.is_dir() {
        Check::ok(label, path.display().to_string())
    } else {
        Check::warn(
            label,
            format!("{} (missing; created on first start)", path.display()),
        )
    }
}

fn database(config: &Config, paths: &Paths) -> Section {
    let policy = &config.database.busy;
    let mut section = Section::new("database");

    if !paths.db_path.exists() {
        section = section.with(Check::warn(
            "pmp.db",
            format!(
                "{} (missing; created on first start)",
                paths.db_path.display()
            ),
        ));
    } else {
        match database_facts(&paths.db_path) {
            Ok(facts) => {
                section = section.with(Check::ok(
                    "pmp.db",
                    format!("{} ({})", paths.db_path.display(), human_size(facts.bytes)),
                ));
                let journal = if facts.journal_mode.eq_ignore_ascii_case("wal") {
                    Status::Ok
                } else {
                    Status::Warn
                };
                section = section.with(Check::new(
                    journal,
                    "journal mode",
                    format!("{} (expected wal)", facts.journal_mode),
                ));
                section = section.with(match facts.schema_version {
                    Some(version) => Check::ok("schema version", version.to_string()),
                    None => Check::warn("schema version", "no migrations recorded"),
                });
            }
            Err(error) => {
                section = section.with(Check::fail(
                    "pmp.db",
                    format!("{}: {error}", paths.db_path.display()),
                ));
            }
        }
    }

    section.with(Check::new(
        Status::Ok,
        "busy timeout",
        format!(
            "{} ms (configured), {} attempts, {}–{} ms backoff",
            policy.busy_timeout.as_millis(),
            policy.max_attempts,
            policy.base_delay.as_millis(),
            policy.max_delay.as_millis()
        ),
    ))
}

/// One run's workspace metadata, as the doctor reads it.
struct WorkspaceRow {
    run_id: i64,
    status: String,
    state: String,
    repository_path: Option<String>,
    path: Option<String>,
    branch: Option<String>,
}

/// Compares the isolated worktrees with the metadata that describes them:
/// stale rows, worktrees Git does not know, branches that vanished and
/// directories no run owns. It only reads, and never removes anything.
fn worktrees(paths: &Paths) -> Section {
    let mut section = Section::new("worktrees");
    if !paths.db_path.is_file() {
        return section.with(Check::ok("runs", "no database yet; nothing to check"));
    }
    let connection =
        match Connection::open_with_flags(&paths.db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(connection) => connection,
            Err(error) => {
                return section.with(Check::warn(
                    "runs",
                    format!("cannot read the database: {error}"),
                ));
            }
        };
    let rows = connection
        .prepare(
            "SELECT id, status, cleanup_state, repository_path, workspace_path, workspace_branch
             FROM agent_runs WHERE cleanup_state IS NOT NULL ORDER BY id",
        )
        .and_then(|mut statement| {
            statement
                .query_map([], |row| {
                    Ok(WorkspaceRow {
                        run_id: row.get(0)?,
                        status: row.get(1)?,
                        state: row.get(2)?,
                        repository_path: row.get(3)?,
                        path: row.get(4)?,
                        branch: row.get(5)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()
        });
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            return section.with(Check::warn(
                "runs",
                format!("cannot read the worktree metadata ({error}); run pmp once to migrate"),
            ));
        }
    };

    let mut problems = 0usize;
    let mut tracked: HashSet<PathBuf> = HashSet::new();
    for row in &rows {
        let label = format!("run #{}", row.run_id);
        let path = row.path.as_deref().map(PathBuf::from);
        if let Some(path) = &path {
            tracked.insert(path.clone());
        }
        let has_worktree = matches!(row.state.as_str(), "active" | "retained");
        let on_disk = path.as_deref().is_some_and(Path::is_dir);

        let issue = match (has_worktree, on_disk) {
            (true, false) => Some(format!(
                "its worktree {} is missing; the metadata is stale. Run `pmp task cleanup {}` to clear it.",
                path.as_deref()
                    .map_or("?".into(), |p| p.display().to_string()),
                row.run_id
            )),
            (false, true) => Some(format!(
                "its worktree {} still exists although PMP marks it {}; remove it with `git worktree remove`.",
                path.as_deref()
                    .map_or("?".into(), |p| p.display().to_string()),
                row.state
            )),
            _ if row.state == "active" && row.status != "running" => Some(format!(
                "the run ended ({}) but its worktree is still marked active; the run was interrupted. Run `pmp task cleanup {}` to review it.",
                row.status, row.run_id
            )),
            _ => None,
        };
        if let Some(issue) = issue {
            problems += 1;
            section = section.with(Check::warn(label.clone(), issue));
        }

        let repository = row.repository_path.as_deref().map(PathBuf::from);
        let Some(repository) = repository.filter(|dir| dir.is_dir()) else {
            if has_worktree {
                problems += 1;
                section = section.with(Check::warn(
                    label,
                    "its repository checkout no longer exists; the worktree cannot be managed by Git",
                ));
            }
            continue;
        };
        if let (true, Some(branch)) = (row.state != "branch_removed", row.branch.as_deref()) {
            let exists = std::process::Command::new("git")
                .arg("-C")
                .arg(&repository)
                .args(["show-ref", "--verify", "--quiet"])
                .arg(format!("refs/heads/{branch}"))
                .status()
                .is_ok_and(|status| status.success());
            if !exists {
                problems += 1;
                section = section.with(Check::warn(
                    format!("run #{}", row.run_id),
                    format!(
                        "branch {branch} no longer exists in {}",
                        repository.display()
                    ),
                ));
            }
        }
        if let (true, Some(path)) = (has_worktree, path.as_deref())
            && let Ok(registered) = workspace::registered_worktrees(&repository)
        {
            let known = registered.iter().any(|entry| entry == path);
            if on_disk && !known {
                problems += 1;
                section = section.with(Check::warn(
                    format!("run #{}", row.run_id),
                    format!(
                        "worktree {} is not registered with git; run `pmp task cleanup {}` or remove the directory",
                        path.display(),
                        row.run_id
                    ),
                ));
            } else if !on_disk && known {
                problems += 1;
                section = section.with(Check::warn(
                    format!("run #{}", row.run_id),
                    format!(
                        "git still lists {} as a worktree; run `git worktree prune`",
                        path.display()
                    ),
                ));
            }
        }
    }

    let mut orphans = 0usize;
    if let Ok(entries) = std::fs::read_dir(&paths.worktrees_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && !tracked.contains(&path) {
                orphans += 1;
                section = section.with(Check::warn(
                    "orphan",
                    format!(
                        "{} is not tracked by any run; remove it with `git worktree remove` once you have reviewed it",
                        path.display()
                    ),
                ));
            }
        }
    }

    if problems == 0 && orphans == 0 {
        section = section.with(Check::ok(
            "worktrees",
            format!("{} tracked, none stale", rows.len()),
        ));
    }
    section
}

fn permissions(paths: &Paths) -> Section {
    let mut section = Section::new("permissions");
    section = section.with(probe("data directory", &paths.data_dir));
    section = section.with(probe("logs directory", &paths.logs_dir));
    if let Some(dir) = paths.config_file.as_deref().and_then(Path::parent) {
        section = section.with(probe("config directory", dir));
    }
    section
}

/// Verifies writability by creating and removing a probe file; this is the only
/// check with a side effect, and it only touches the directory it tests.
fn probe(label: &str, dir: &Path) -> Check {
    match std::fs::create_dir_all(dir).and_then(|()| {
        let probe = dir.join(format!(".pmp-doctor-{}", std::process::id()));
        std::fs::write(&probe, b"")?;
        std::fs::remove_file(&probe)
    }) {
        Ok(()) => Check::ok(label, "writable"),
        Err(error) => Check::fail(label, format!("not writable: {error}")),
    }
}

fn agents(config: &Config) -> Section {
    let mut section = Section::new("agents");
    if config.agents.is_empty() {
        return section.with(Check::ok(
            "profiles",
            "none configured; run 'pmp agents setup'",
        ));
    }
    let path = std::env::var_os("PATH");
    for (name, profile) in &config.agents {
        section = section.with(match resolve_command(&profile.command, path.as_deref()) {
            Some(binary) => Check::ok(name, binary.display().to_string()),
            None => Check::fail(
                name,
                format!(
                    "{} not found in PATH; install it, then run 'pmp agents test {name}'",
                    profile.command
                ),
            ),
        });
    }
    section
}

/// Resolves `command` to an executable: an explicit path must exist as one, a
/// bare name is searched in `path` (the process `PATH` in production).
pub fn resolve_command(command: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    let explicit = Path::new(command);
    if explicit.components().count() > 1 {
        return is_executable(explicit).then(|| explicit.to_path_buf());
    }
    std::env::split_paths(path?)
        .map(|dir| dir.join(command))
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;

    std::fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn logging(config: &Config, paths: &Paths) -> Section {
    let mut section = Section::new("logging").with(Check::ok(
        "level",
        format!("{} (override with PMP_LOG)", config.logging.level),
    ));
    section = section.with(
        match logging::destination(&config.logging, &paths.logs_dir) {
            None => Check::warn("file", "disabled ([logging] file is empty)"),
            Some(path) if path.exists() => Check::ok("file", path.display().to_string()),
            Some(path) => Check::warn(
                "file",
                format!("{} (missing; created on first start)", path.display()),
            ),
        },
    );
    section
}

/// What SQLite reports for the shared database, read without migrating it.
struct DatabaseFacts {
    journal_mode: String,
    schema_version: Option<i64>,
    bytes: u64,
}

fn database_facts(path: &Path) -> Result<DatabaseFacts, String> {
    let bytes = std::fs::metadata(path)
        .map_err(|error| error.to_string())?
        .len();
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| error.to_string())?;
    let journal_mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .map_err(|error| error.to_string())?;
    let has_history: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master \
             WHERE type = 'table' AND name = 'refinery_schema_history')",
            [],
            |row| row.get(0),
        )
        .map_err(|error| error.to_string())?;
    let schema_version = if has_history {
        connection
            .query_row(
                "SELECT MAX(version) FROM refinery_schema_history",
                [],
                |row| row.get(0),
            )
            .map_err(|error| error.to_string())?
    } else {
        None
    };
    Ok(DatabaseFacts {
        journal_mode,
        schema_version,
        bytes,
    })
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::db::busy::BusyOptions;
    use crate::db::sqlite::SqliteRepository;
    use crate::domain::agent_run::CleanupState;

    #[test]
    fn renders_sections_and_a_summary() {
        let mut report = Report::new("1.2.3");
        report.push(
            Section::new("environment")
                .with(Check::ok("version", "1.2.3"))
                .with(Check::warn("config", "not found")),
        );
        report.push(Section::new("database").with(Check::fail("pmp.db", "unreadable")));

        assert_eq!(
            report.render(),
            "pmp doctor 1.2.3\n\
             \n\
             environment\n\
             \x20 ok    version: 1.2.3\n\
             \x20 warn  config: not found\n\
             \n\
             database\n\
             \x20 fail  pmp.db: unreadable\n\
             \n\
             summary: 1 ok, 1 warn, 1 fail\n"
        );
        assert!(report.has_failures());
        assert_eq!(report.counts(), (1, 1, 1));
    }

    #[test]
    fn the_agents_section_points_at_setup_and_test() {
        let empty = agents(&Config::default());
        assert_eq!(
            empty.checks[0].detail,
            "none configured; run 'pmp agents setup'"
        );

        let config = Config::from_sources(
            Some("[agents.sim]\ncommand = \"pmp-agent-that-does-not-exist\"\n"),
            None,
            |_| None,
        );
        let section = agents(&config);
        assert_eq!(section.checks[0].status, Status::Fail);
        assert!(
            section.checks[0].detail.contains("pmp agents test sim"),
            "{:?}",
            section.checks[0]
        );
    }

    #[test]
    fn configuration_reports_exports_and_update_cache_paths_from_paths() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_root(dir.path());
        let section = configuration(&paths);

        let exports = section
            .checks
            .iter()
            .find(|check| check.label == "exports")
            .expect("exports check");
        assert_eq!(exports.status, Status::Ok);
        assert_eq!(exports.detail, paths.exports_dir.display().to_string());

        let update_cache = section
            .checks
            .iter()
            .find(|check| check.label == "update cache")
            .expect("update cache check");
        assert_eq!(update_cache.status, Status::Ok);
        assert_eq!(
            update_cache.detail,
            paths.update_check_file.display().to_string()
        );
        assert!(paths.exports_dir.starts_with(&paths.data_dir));
        assert!(paths.update_check_file.starts_with(&paths.data_dir));
    }

    #[test]
    fn a_missing_database_is_only_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_root(dir.path());

        let report = report_with(&Config::default(), &paths);
        let text = report.render();

        assert!(text.starts_with("pmp doctor "), "{text}");
        assert!(text.contains("warn  pmp.db: "), "{text}");
        assert!(text.contains("missing; created on first start"), "{text}");
        assert!(text.contains("ok    profiles: none configured"), "{text}");
        assert!(!report.has_failures(), "{text}");
    }

    #[test]
    fn a_migrated_database_reports_wal_and_the_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_root(dir.path());
        std::fs::create_dir_all(&paths.data_dir).unwrap();
        let repository =
            SqliteRepository::open_with(&paths.db_path, BusyOptions::default()).expect("db opens");
        drop(repository);

        let report = report_with(&Config::default(), &paths);

        let database = report
            .sections
            .iter()
            .find(|section| section.title == "database")
            .expect("database section");
        let journal = database
            .checks
            .iter()
            .find(|check| check.label == "journal mode")
            .expect("journal mode check");
        assert_eq!(journal.status, Status::Ok, "{journal:?}");
        assert!(journal.detail.starts_with("wal"), "{journal:?}");

        let schema = database
            .checks
            .iter()
            .find(|check| check.label == "schema version")
            .expect("schema version check");
        assert_eq!(schema.status, Status::Ok, "{schema:?}");
        assert!(schema.detail.parse::<i64>().is_ok(), "{schema:?}");
    }

    /// A store with one task and the given run workspaces, for the worktree
    /// checks.
    fn store_with_runs(paths: &Paths, workspaces: &[(&str, CleanupState)]) -> i64 {
        use crate::db::repository::{
            ProjectRepository, RepositoryPolicy, RunRepository, TaskRepository,
        };
        use crate::domain::agent_run::{AgentRunStatus, RunWorkspace};
        use crate::domain::task::{Priority, Status};

        std::fs::create_dir_all(&paths.data_dir).unwrap();
        let repo =
            SqliteRepository::open_with(&paths.db_path, BusyOptions::default()).expect("db opens");
        let project = repo.create_project("Alpha", "", None).unwrap();
        let version = repo.default_version_id(project.id.unwrap()).unwrap();
        let task = repo
            .create_task(
                project.id.unwrap(),
                version,
                "Implement C22",
                "",
                Status::Todo,
                Priority::Medium,
            )
            .unwrap()
            .id
            .unwrap();
        for (index, (path, state)) in workspaces.iter().enumerate() {
            let run = repo.begin_agent_run(task, "claude", "sess").unwrap();
            repo.attach_agent_run_workspace(
                run.id.unwrap(),
                &RunWorkspace {
                    repository_path: paths
                        .data_dir
                        .join("no-such-checkout")
                        .display()
                        .to_string(),
                    path: path.to_string(),
                    branch: format!("pmp/task-{task}-run-{index}"),
                    base_commit: "0123456789abcdef".to_string(),
                    state: CleanupState::Active,
                },
            )
            .unwrap();
            if *state != CleanupState::Active {
                repo.finish_agent_run(
                    run.id.unwrap(),
                    AgentRunStatus::Finished,
                    Some("end_turn"),
                    "done",
                    "note",
                )
                .unwrap();
                repo.set_agent_run_cleanup_state(run.id.unwrap(), *state)
                    .unwrap();
            }
        }
        task
    }

    #[test]
    fn a_healthy_store_has_no_stale_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_root(dir.path());
        store_with_runs(&paths, &[]);

        let section = worktrees(&paths);

        assert_eq!(section.checks.len(), 1, "{section:?}");
        assert_eq!(section.checks[0].status, Status::Ok);
        assert_eq!(section.checks[0].detail, "0 tracked, none stale");
    }

    #[test]
    fn stale_metadata_and_orphan_directories_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_root(dir.path());
        let vanished = paths.worktrees_dir.join("run-1");
        let removed_but_present = paths.worktrees_dir.join("run-2");
        std::fs::create_dir_all(&removed_but_present).unwrap();
        store_with_runs(
            &paths,
            &[
                (vanished.to_str().unwrap(), CleanupState::Retained),
                (removed_but_present.to_str().unwrap(), CleanupState::Removed),
            ],
        );
        let orphan = paths.worktrees_dir.join("run-99");
        std::fs::create_dir_all(&orphan).unwrap();

        let section = worktrees(&paths);
        let text = section
            .checks
            .iter()
            .map(|check| format!("{} {}: {}", check.status.tag(), check.label, check.detail))
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            text.contains("its worktree") && text.contains("is missing"),
            "{text}"
        );
        assert!(
            text.contains("still exists although PMP marks it removed"),
            "{text}"
        );
        assert!(
            text.contains(&format!("{} is not tracked by any run", orphan.display())),
            "{text}"
        );
        assert!(
            section
                .checks
                .iter()
                .all(|check| check.status == Status::Warn),
            "stale metadata is a warning, not a failure: {text}"
        );
    }

    #[test]
    fn a_missing_checkout_is_reported_for_a_retained_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_root(dir.path());
        let kept = paths.worktrees_dir.join("run-5");
        std::fs::create_dir_all(&kept).unwrap();
        store_with_runs(&paths, &[(kept.to_str().unwrap(), CleanupState::Retained)]);

        let section = worktrees(&paths);
        assert!(
            section.checks.iter().any(|check| check
                .detail
                .contains("repository checkout no longer exists")),
            "{section:?}"
        );
    }

    #[test]
    fn an_unwritable_directory_is_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_root(dir.path());
        std::fs::create_dir_all(paths.data_dir.parent().unwrap()).unwrap();
        std::fs::write(&paths.data_dir, b"not a directory").unwrap();

        let report = report_with(&Config::default(), &paths);

        assert!(report.has_failures());
        let text = report.render();
        assert!(text.contains("fail  data directory"), "{text}");
        assert!(text.contains("fail  logs directory"), "{text}");
    }

    #[test]
    fn resolves_bare_names_in_the_search_path() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("agent");
        std::fs::write(&binary, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let path = std::env::join_paths([dir.path()]).unwrap();
        assert_eq!(resolve_command("agent", Some(&path)), Some(binary.clone()));
        assert_eq!(resolve_command("missing", Some(&path)), None);

        let explicit = binary.display().to_string();
        assert_eq!(resolve_command(&explicit, None), Some(binary));
        assert_eq!(resolve_command("/nope/missing", None), None);
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(2048), "2.0 KiB");
        assert_eq!(human_size(3 * 1024 * 1024), "3.0 MiB");
    }
}
