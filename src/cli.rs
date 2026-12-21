// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Shared command-line infrastructure: invocation outcomes, exit-code
//! reporting and the composition helper that opens the store for the CLI and
//! the binary.

use std::fs::File;
use std::path::Path;

use anyhow::Context;

use crate::config::Config;
use crate::db::sqlite::SqliteRepository;
use crate::domain::error::AppError;
use crate::paths::Paths;

/// Exit code and streams of one invocation. Keeping them in a value makes the
/// whole command testable without spawning a process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    /// A successful invocation that writes `stdout` and nothing to stderr.
    pub fn ok(stdout: impl Into<String>) -> Self {
        Self {
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    /// A failed invocation with exit code 1 and a line on stderr.
    pub fn failure(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            stdout: String::new(),
            stderr: format!("{}\n", message.into()),
        }
    }

    /// Prints the outcome to stdout/stderr and returns its exit code.
    pub fn print(&self) -> i32 {
        print!("{}", self.stdout);
        eprint!("{}", self.stderr);
        self.code
    }
}

/// Ensures the data directory exists and opens the store with the database
/// lock policy resolved in `config`. Commands keep their own error prefix and
/// decide whether to initialize logging around this step.
pub fn open_store(config: &Config, paths: &Paths) -> anyhow::Result<SqliteRepository> {
    paths.ensure_data_dir().context("create data directory")?;
    let repo = SqliteRepository::open_with(&paths.db_path, config.database.busy)?;
    Ok(repo)
}

/// Writes `contents` to `path` through a temporary file in the same directory,
/// flushing before the rename, so the destination is never half written.
pub(crate) fn write_atomically(path: &Path, contents: &str) -> Result<(), AppError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|error| {
        AppError::Validation(format!(
            "cannot create the output directory {}: {error}",
            parent.display()
        ))
    })?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "snapshot.json".to_string());
    let tmp = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    std::fs::write(&tmp, contents).map_err(|error| {
        AppError::Validation(format!("cannot write {}: {error}", tmp.display()))
    })?;
    if let Ok(file) = File::open(&tmp) {
        let _ = file.sync_all();
    }
    std::fs::rename(&tmp, path).map_err(|error| {
        let _ = std::fs::remove_file(&tmp);
        AppError::Validation(format!("cannot write {}: {error}", path.display()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outcomes_carry_the_exit_code_and_the_right_stream() {
        let success = Outcome::ok("done\n");
        assert_eq!(success.code, 0);
        assert_eq!(success.stdout, "done\n");
        assert!(success.stderr.is_empty());

        let failure = Outcome::failure("broken");
        assert_eq!(failure.code, 1);
        assert!(failure.stdout.is_empty());
        assert_eq!(failure.stderr, "broken\n");
    }

    #[test]
    fn open_store_creates_the_data_directory_and_database() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("custom-pmp");
        let paths = Paths::from_sources(Some(&data_dir), None, None).unwrap();

        let repo = open_store(&Config::default(), &paths).expect("the store opens");

        assert!(data_dir.is_dir());
        assert!(paths.db_path.is_file());
        drop(repo);
    }

    #[test]
    fn write_atomically_creates_parents_and_replaces_the_destination() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested").join("out.txt");

        write_atomically(&target, "first").unwrap();
        write_atomically(&target, "second").unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "second");
    }
}
