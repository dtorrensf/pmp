// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The PMP MCP server PMP injects into every ACP session.
//!
//! The agent talks to the same binary and the same database as the TUI, but the
//! server is scoped to the task's project (M8), so the agent cannot read or
//! change work from another project. Writing through the MCP server is the
//! only supported path: the TUI then refreshes from the shared SQLite store
//! instead of writing a second copy of the agent's notes.

use std::path::Path;

use super::protocol::{EnvVariable, McpServer};

pub use crate::paths::PMP_DATA_DIR_ENV;

/// Name the agent sees in `session/new`.
pub const PMP_MCP_NAME: &str = "pmp";

/// Builds the `mcpServers` entry for `project_id`.
///
/// `data_dir` is PMP's complete data directory (`<data>/pmp`); it is passed to
/// the child as `PMP_DATA_DIR` so `pmp mcp` opens the same `pmp.db` on Linux,
/// macOS and Windows. When it is unknown the child inherits PMP's environment,
/// which resolves the same paths in the normal case.
pub fn pmp_mcp_server(
    executable: &Path,
    project_id: i64,
    run_id: i64,
    task_id: i64,
    data_dir: Option<&Path>,
) -> McpServer {
    let env = data_dir
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| {
            vec![EnvVariable {
                name: PMP_DATA_DIR_ENV.to_string(),
                value: dir.to_string_lossy().into_owned(),
            }]
        })
        .unwrap_or_default();

    McpServer {
        name: PMP_MCP_NAME.to_string(),
        command: executable.to_string_lossy().into_owned(),
        args: vec![
            "mcp".to_string(),
            "--project".to_string(),
            project_id.to_string(),
            "--run-id".to_string(),
            run_id.to_string(),
            "--task-id".to_string(),
            task_id.to_string(),
        ],
        env,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_server_is_scoped_to_the_project_and_reuses_the_executable() {
        let server = pmp_mcp_server(Path::new("/usr/bin/pmp"), 42, 7, 9, None);
        assert_eq!(server.name, "pmp");
        assert_eq!(server.command, "/usr/bin/pmp");
        assert_eq!(
            server.args,
            ["mcp", "--project", "42", "--run-id", "7", "--task-id", "9"]
        );
        assert!(server.env.is_empty());
        assert_eq!(
            serde_json::to_value(&server).unwrap(),
            json!({
                "name": "pmp",
                "command": "/usr/bin/pmp",
                "args": ["mcp", "--project", "42", "--run-id", "7", "--task-id", "9"]
            })
        );
    }

    #[test]
    fn the_data_dir_keeps_the_server_on_the_same_database() {
        let server = pmp_mcp_server(
            Path::new("/usr/bin/pmp"),
            7,
            11,
            13,
            Some(Path::new("/home/me/.local/share/pmp")),
        );
        assert_eq!(
            server.env,
            [EnvVariable {
                name: "PMP_DATA_DIR".to_string(),
                value: "/home/me/.local/share/pmp".to_string(),
            }]
        );
        assert_eq!(
            serde_json::to_value(&server).unwrap()["env"],
            json!([{ "name": "PMP_DATA_DIR", "value": "/home/me/.local/share/pmp" }])
        );
    }

    #[test]
    fn a_relative_data_dir_is_still_passed_to_the_server() {
        let server = pmp_mcp_server(Path::new("pmp"), 1, 2, 3, Some(Path::new("pmp")));
        assert_eq!(
            server.env,
            [EnvVariable {
                name: "PMP_DATA_DIR".to_string(),
                value: "pmp".to_string(),
            }]
        );
    }
}
