// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
pub mod acp;
pub mod agents_cli;
pub mod app;
pub mod application;
pub mod cli;
pub mod config;
pub mod config_cli;
pub mod config_file;
pub mod db;
pub mod doctor;
pub mod domain;
pub mod editor;
pub mod logging;
pub mod paths;
pub mod release_cli;
pub mod screens;
pub mod snapshot_cli;
pub mod task_cli;
pub mod tui;
pub mod update;
pub mod workspace;

pub use db::repository;

pub mod mcp;

/// An absolute working directory valid on every platform, for tests that
/// exercise path validation rules.
#[cfg(test)]
pub(crate) fn test_working_dir() -> &'static str {
    if cfg!(windows) {
        r"C:\home\me\repo"
    } else {
        "/home/me/repo"
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[allow(unused_imports)]
    fn lib_reexports_public_modules() {
        use crate::{
            acp, agents_cli, app, application, cli, config_file, db, doctor, domain, logging, mcp,
            paths, release_cli, repository, screens, snapshot_cli, task_cli, tui, workspace,
        };
    }
}
