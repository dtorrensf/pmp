// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Opening a directory in the user's external editor.
//!
//! The command is always started directly with the directory as its last
//! argument: no shell interprets paths or arguments. Terminal editors block
//! until they exit; GUI editors that detach return immediately, and the TUI
//! redraws in both cases.

use std::path::Path;
use std::process::{Command, ExitStatus};

use thiserror::Error;

use crate::config::EditorConfig;

/// Why a directory could not be opened in the editor. Every message is meant
/// for the user and says what to fix.
#[derive(Debug, Error)]
pub enum EditorError {
    #[error(
        "no editor configured; set [editor] command in config.toml \
         (for example 'pmp config set editor.command nvim') or set PMP_EDITOR, VISUAL or EDITOR"
    )]
    NotConfigured,
    #[error("directory '{}' does not exist", .0.display())]
    Missing(std::path::PathBuf),
    #[error("'{}' is not a directory", .0.display())]
    NotDirectory(std::path::PathBuf),
    #[error(
        "cannot launch editor '{command}': {source}; check [editor] command in config.toml \
         or set PMP_EDITOR, VISUAL or EDITOR"
    )]
    Spawn {
        command: String,
        #[source]
        source: std::io::Error,
    },
    #[error("editor '{command}' failed ({status}); check its command and arguments")]
    Failed { command: String, status: ExitStatus },
}

/// Validates the resolved editor and target directory without starting
/// anything. Used both before suspending the terminal and by [`open_directory`].
pub fn validate(editor: &EditorConfig, directory: &Path) -> Result<(), EditorError> {
    let command = editor
        .command
        .as_deref()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .ok_or(EditorError::NotConfigured)?;
    let _ = command;
    if !directory.exists() {
        return Err(EditorError::Missing(directory.to_path_buf()));
    }
    if !directory.is_dir() {
        return Err(EditorError::NotDirectory(directory.to_path_buf()));
    }
    Ok(())
}

/// Builds the command for opening `directory` in `editor`, with the directory
/// as the final argument and no shell in between.
pub fn command(editor: &EditorConfig, directory: &Path) -> Result<Command, EditorError> {
    validate(editor, directory)?;
    let command = editor
        .command
        .as_deref()
        .map(str::trim)
        .filter(|command| !command.is_empty())
        .ok_or(EditorError::NotConfigured)?;
    let mut process = Command::new(command);
    process.args(&editor.args);
    process.arg(directory);
    Ok(process)
}

/// Starts the editor, waits for it to finish and reports spawn failures and
/// non-zero exits. The child is always reaped by `status`.
pub fn open_directory(editor: &EditorConfig, directory: &Path) -> Result<(), EditorError> {
    let mut process = command(editor, directory)?;
    let command = editor
        .command
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let status = process.status().map_err(|source| EditorError::Spawn {
        command: command.clone(),
        source,
    })?;
    if !status.success() {
        return Err(EditorError::Failed { command, status });
    }
    Ok(())
}

#[cfg(test)]
mod tests;
