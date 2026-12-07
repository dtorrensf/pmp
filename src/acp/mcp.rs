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

/// Name the agent sees in `session/new`.
pub const PMP_MCP_NAME: &str = "pmp";

/// Environment variable that roots the XDG data directory of the injected
/// server, so it opens the database of the running PMP process.
pub const XDG_DATA_HOME_ENV: &str = "XDG_DATA_HOME";

/// Builds the `mcpServers` entry for `project_id`.
///
/// `data_dir` is PMP's data directory (`<data>/pmp`); its parent is what
/// `XDG_DATA_HOME` must point to for `pmp mcp` to discover the same
/// `pmp.db`. When it is unknown the child inherits PMP's environment, which
/// resolves the same paths in the normal case.
pub fn pmp_mcp_server(
    executable: &Path,
    project_id: i64,
    run_id: i64,
    task_id: i64,
    data_dir: Option<&Path>,
) -> McpServer {
    let env = data_dir
        .and_then(Path::parent)
        .filter(|data_home| !data_home.as_os_str().is_empty())
        .map(|data_home| {
            vec![EnvVariable {
                name: XDG_DATA_HOME_ENV.to_string(),
                value: data_home.to_string_lossy().into_owned(),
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
    fn the_data_home_keeps_the_server_on_the_same_database() {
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
                name: "XDG_DATA_HOME".to_string(),
                value: "/home/me/.local/share".to_string(),
            }]
        );
        assert_eq!(
            serde_json::to_value(&server).unwrap()["env"],
            json!([{ "name": "XDG_DATA_HOME", "value": "/home/me/.local/share" }])
        );
    }

    #[test]
    fn a_data_dir_without_parent_does_not_invent_an_environment() {
        let server = pmp_mcp_server(Path::new("pmp"), 1, 2, 3, Some(Path::new("pmp")));
        assert!(server.env.is_empty());
    }
}
