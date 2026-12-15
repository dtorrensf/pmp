// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Filesystem locations, resolved once at startup.
//!
//! One [`Paths`] value is built in the composition root and passed to the
//! repository, the logger and `pmp doctor`, so every component agrees on where
//! the configuration, the database and the logs live.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::config::CONFIG_FILE;

/// Environment variable that overrides the complete PMP data directory.
pub const PMP_DATA_DIR_ENV: &str = "PMP_DATA_DIR";

/// Environment variable that overrides the base configuration directory.
pub const XDG_CONFIG_HOME_ENV: &str = "XDG_CONFIG_HOME";

/// Every path PMP reads or writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// `~/.config/pmp/config.toml` (or the platform equivalent);
    /// `None` when no config directory is known.
    pub config_file: Option<PathBuf>,
    /// `~/.local/share/pmp` (or the platform equivalent), holding the database,
    /// its backups, the exports and the logs.
    pub data_dir: PathBuf,
    /// `~/.local/share/pmp/logs`, where the structured logs are written.
    pub logs_dir: PathBuf,
    /// `~/.local/share/pmp/pmp.db`, the shared SQLite database.
    pub db_path: PathBuf,
    /// `~/.local/share/pmp/worktrees`, where each agent run gets its own Git
    /// worktree (`run-<run id>`). Outside every project checkout.
    pub worktrees_dir: PathBuf,
}

impl Paths {
    /// Resolves the platform directories for this process.
    pub fn discover() -> anyhow::Result<Self> {
        let override_dir = std::env::var_os(PMP_DATA_DIR_ENV);
        let data_dir = resolve_data_dir(override_dir.as_deref().map(Path::new), dirs::data_dir())?;
        Ok(Self {
            config_file: config_dir().map(|dir| dir.join(CONFIG_FILE)),
            logs_dir: data_dir.join("logs"),
            db_path: data_dir.join("pmp.db"),
            worktrees_dir: data_dir.join("worktrees"),
            data_dir,
        })
    }

    /// Creates the data directory so the database and the logs can be created.
    pub fn ensure_data_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)
    }

    /// Paths rooted at `root`, for tests and sandboxes.
    #[cfg(test)]
    pub fn in_root(root: &std::path::Path) -> Self {
        let data_dir = root.join("data").join("pmp");
        Self {
            config_file: Some(root.join("config").join(CONFIG_FILE)),
            logs_dir: data_dir.join("logs"),
            db_path: data_dir.join("pmp.db"),
            worktrees_dir: data_dir.join("worktrees"),
            data_dir,
        }
    }
}

/// Resolves the base configuration directory. `XDG_CONFIG_HOME` wins when set
/// and non-empty on every platform, matching the documented behavior; an
/// empty or unset value falls back to the platform config directory.
pub fn config_dir() -> Option<PathBuf> {
    let override_dir = std::env::var_os(XDG_CONFIG_HOME_ENV);
    resolve_config_dir(override_dir.as_deref().map(Path::new), dirs::config_dir())
}

/// Pure helper behind [`config_dir`].
fn resolve_config_dir(
    override_dir: Option<&Path>,
    platform_config_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    override_dir
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or(platform_config_dir)
}

/// Picks the data directory from an explicit `PMP_DATA_DIR` override or the
/// platform data directory. Pure so tests never need to mutate the process
/// environment.
fn resolve_data_dir(
    override_dir: Option<&Path>,
    platform_data_dir: Option<PathBuf>,
) -> anyhow::Result<PathBuf> {
    if let Some(dir) = override_dir.filter(|dir| !dir.as_os_str().is_empty()) {
        return Ok(dir.to_path_buf());
    }
    platform_data_dir
        .map(|dir| dir.join("pmp"))
        .context("locate data directory")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_override_uses_the_base_directory_on_every_platform() {
        let resolved = resolve_config_dir(
            Some(Path::new("/custom/config")),
            Some(PathBuf::from("/home/me/Library/Application Support")),
        );
        assert_eq!(resolved, Some(PathBuf::from("/custom/config")));
    }

    #[test]
    fn an_empty_config_override_falls_back_to_the_platform_directory() {
        let resolved =
            resolve_config_dir(Some(Path::new("")), Some(PathBuf::from("/home/me/.config")));
        assert_eq!(resolved, Some(PathBuf::from("/home/me/.config")));
    }

    #[test]
    fn a_missing_config_override_and_platform_directory_is_none() {
        assert_eq!(resolve_config_dir(None, None), None);
    }

    #[test]
    fn an_override_uses_the_complete_data_directory() {
        let resolved = resolve_data_dir(
            Some(Path::new("/custom/pmp-data")),
            Some(PathBuf::from("/home/me/.local/share")),
        )
        .unwrap();
        assert_eq!(resolved, PathBuf::from("/custom/pmp-data"));
    }

    #[test]
    fn an_empty_override_falls_back_to_the_platform_data_directory() {
        let resolved = resolve_data_dir(
            Some(Path::new("")),
            Some(PathBuf::from("/home/me/.local/share")),
        )
        .unwrap();
        assert_eq!(resolved, PathBuf::from("/home/me/.local/share/pmp"));
    }

    #[test]
    fn a_missing_override_and_platform_directory_is_an_error() {
        assert!(resolve_data_dir(None, None).is_err());
    }
}
