// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Local catalog of ACP agents supported by `pmp agents`.
//!
//! The catalog is versioned with the binary: PMP never downloads a remote list
//! and never installs anything. Each entry describes how to launch the agent
//! over stdio ACP, where its official install instructions live and which
//! environment variables matter. Commands and arguments were checked against
//! the [ACP Registry](https://github.com/agentclientprotocol/registry) and each
//! project's own documentation.
//!
//! Detection answers a different question from `pmp doctor`: not only whether
//! the executable exists, but whether a matching `[agents.<name>]` profile is
//! configured. A profile is matched to an entry when its command's file name is
//! one of the entry's executables, or when the profile is named after the
//! entry.

use std::ffi::OsStr;
use std::path::PathBuf;

use crate::config::Config;
use crate::doctor::resolve_command;

/// The platforms whose invocation can differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
    Windows,
    Other,
}

impl Platform {
    /// The platform this binary was built for.
    pub fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Other
        }
    }
}

/// One supported agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogEntry {
    /// Stable id, also the suggested profile name.
    pub id: &'static str,
    /// Name shown to the user.
    pub name: &'static str,
    /// One-line description of the agent.
    pub description: &'static str,
    /// Executables that, when found in `PATH`, mean the agent is installed.
    pub executables: &'static [&'static str],
    /// Arguments that turn the executable into a stdio ACP server.
    pub args: &'static [&'static str],
    /// Invocation overrides for platforms that need different arguments.
    pub platform_args: &'static [(Platform, &'static [&'static str])],
    /// Official install command, when it is a single copy-paste line.
    pub install_command: Option<&'static str>,
    /// Official installation documentation.
    pub install_url: &'static str,
    /// How the agent authenticates, in one sentence.
    pub auth: &'static str,
    /// Environment variables the agent reads. Only names; PMP never reads or
    /// prints their values.
    pub env: &'static [&'static str],
}

impl CatalogEntry {
    /// Args to launch this entry on `platform`.
    pub fn args_for(&self, platform: Platform) -> &'static [&'static str] {
        self.platform_args
            .iter()
            .find(|(candidate, _)| *candidate == platform)
            .map(|(_, args)| *args)
            .unwrap_or(self.args)
    }

    /// Whether a configured command starts this agent, judging by its file
    /// name (`/usr/local/bin/codex-acp` matches `codex-acp`). Both separators
    /// are accepted so a Windows path matches on any host.
    pub fn owns_command(&self, command: &str) -> bool {
        let trimmed = command.trim();
        let name = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
        let name = name.to_ascii_lowercase();
        self.executables.iter().any(|executable| {
            let executable = executable.to_ascii_lowercase();
            name == executable
                || name.strip_suffix(".exe") == Some(executable.as_str())
                || name.strip_suffix(".cmd") == Some(executable.as_str())
        })
    }
}

/// The catalog, checked against the ACP Registry on 2026-11-27. Keep it in
/// this order: it is the order the assistant shows.
pub const CATALOG: &[CatalogEntry] = &[
    CatalogEntry {
        id: "claude",
        name: "Claude Agent",
        description: "ACP adapter for Anthropic's Claude Agent SDK",
        executables: &["claude-agent-acp"],
        args: &[],
        platform_args: &[],
        install_command: Some("npm install -g @agentclientprotocol/claude-agent-acp"),
        install_url: "https://github.com/agentclientprotocol/claude-agent-acp",
        auth: "Authenticate through the agent's login when the client asks for it",
        env: &["CLAUDE_CODE_EXECUTABLE"],
    },
    CatalogEntry {
        id: "codex",
        name: "Codex",
        description: "ACP adapter for OpenAI's Codex CLI",
        executables: &["codex-acp"],
        args: &[],
        platform_args: &[],
        install_command: Some("npm install -g @agentclientprotocol/codex-acp"),
        install_url: "https://github.com/agentclientprotocol/codex-acp",
        auth: "ChatGPT login through ACP, or an API key",
        env: &["CODEX_API_KEY", "OPENAI_API_KEY", "CODEX_PATH"],
    },
    CatalogEntry {
        id: "gemini",
        name: "Gemini CLI",
        description: "Google's official Gemini CLI",
        executables: &["gemini"],
        args: &["--acp"],
        platform_args: &[],
        install_command: Some("npm install -g @google/gemini-cli"),
        install_url: "https://github.com/google-gemini/gemini-cli",
        auth: "Sign in with Google when prompted, or use an API key",
        env: &["GEMINI_API_KEY", "GOOGLE_AI_API_KEY"],
    },
    CatalogEntry {
        id: "copilot",
        name: "GitHub Copilot",
        description: "GitHub Copilot CLI",
        executables: &["copilot"],
        args: &["--acp"],
        platform_args: &[],
        install_command: Some("npm install -g @github/copilot"),
        install_url: "https://github.com/github/copilot-cli",
        auth: "Run /login in the CLI, or export a fine-grained token",
        env: &["GH_TOKEN", "GITHUB_TOKEN"],
    },
    CatalogEntry {
        id: "cursor",
        name: "Cursor",
        description: "Cursor's coding agent CLI",
        executables: &["cursor-agent"],
        args: &["acp"],
        platform_args: &[],
        install_command: None,
        install_url: "https://cursor.com/docs/cli/acp",
        auth: "Run `cursor-agent login`, or use an API key",
        env: &["CURSOR_API_KEY"],
    },
    CatalogEntry {
        id: "goose",
        name: "goose",
        description: "Block's open source local agent",
        executables: &["goose"],
        args: &["acp"],
        platform_args: &[],
        install_command: None,
        install_url: "https://block.github.io/goose/docs/getting-started/installation",
        auth: "Run `goose configure` to pick a provider and model",
        env: &[],
    },
    CatalogEntry {
        id: "opencode",
        name: "OpenCode",
        description: "The open source coding agent",
        executables: &["opencode"],
        args: &["acp"],
        platform_args: &[],
        install_command: None,
        install_url: "https://opencode.ai/docs",
        auth: "Run `opencode auth login` to add a provider",
        env: &[],
    },
    CatalogEntry {
        id: "pi",
        name: "Pi",
        description: "ACP adapter for the pi coding agent (needs `pi` in PATH)",
        executables: &["pi-acp"],
        args: &[],
        platform_args: &[],
        install_command: Some("npm install -g pi-acp"),
        install_url: "https://github.com/svkozak/pi-acp",
        auth: "Configure pi's model providers and API keys with pi itself",
        env: &[],
    },
    CatalogEntry {
        id: "qwen",
        name: "Qwen Code",
        description: "Alibaba's Qwen coding assistant",
        executables: &["qwen"],
        args: &["--acp"],
        platform_args: &[],
        install_command: Some("npm install -g @qwen-code/qwen-code"),
        install_url: "https://github.com/QwenLM/qwen-code",
        auth: "Run /auth inside the session, or configure an OpenAI-compatible endpoint",
        env: &["OPENAI_API_KEY", "OPENAI_BASE_URL", "OPENAI_MODEL"],
    },
];

/// Looks up one entry by its stable id.
pub fn find(id: &str) -> Option<&'static CatalogEntry> {
    let id = id.trim();
    CATALOG.iter().find(|entry| entry.id == id)
}

/// What detection found for one catalog entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub entry: &'static CatalogEntry,
    /// The first executable of the entry found in the injected `PATH`.
    pub binary: Option<PathBuf>,
    /// Configured profiles that belong to this entry.
    pub profiles: Vec<String>,
}

impl Detection {
    pub fn state(&self) -> State {
        match (&self.binary, self.profiles.is_empty()) {
            (Some(_), false) => State::InstalledAndConfigured,
            (Some(_), true) => State::InstalledWithoutProfile,
            (None, false) => State::ConfiguredWithoutExecutable,
            (None, true) => State::NotInstalled,
        }
    }
}

/// The four states the assistant reports for a catalog entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    InstalledAndConfigured,
    InstalledWithoutProfile,
    ConfiguredWithoutExecutable,
    NotInstalled,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::InstalledAndConfigured => "installed and configured",
            Self::InstalledWithoutProfile => "installed, no profile",
            Self::ConfiguredWithoutExecutable => "configured, executable not found",
            Self::NotInstalled => "not installed",
        }
    }
}

/// Detects every catalog entry against the process `PATH` and `config`.
pub fn detect(config: &Config) -> Vec<Detection> {
    let path = std::env::var_os("PATH");
    detect_with(config, path.as_deref())
}

/// Detects every catalog entry against an injected `PATH`, so tests do not
/// depend on what is installed on the machine.
pub fn detect_with(config: &Config, path: Option<&OsStr>) -> Vec<Detection> {
    CATALOG
        .iter()
        .map(|entry| {
            let binary = entry
                .executables
                .iter()
                .find_map(|executable| resolve_command(executable, path));
            let profiles = config
                .agents
                .iter()
                .filter(|(name, profile)| {
                    name.as_str() == entry.id || entry.owns_command(&profile.command)
                })
                .map(|(name, _)| name.clone())
                .collect();
            Detection {
                entry,
                binary,
                profiles,
            }
        })
        .collect()
}

/// Configured profile names that no catalog entry recognizes: custom agents
/// the user wired by hand.
pub fn custom_profiles(config: &Config) -> Vec<&str> {
    config
        .agents
        .iter()
        .filter(|(name, profile)| {
            !CATALOG
                .iter()
                .any(|entry| name.as_str() == entry.id || entry.owns_command(&profile.command))
        })
        .map(|(name, _)| name.as_str())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_is_well_formed() {
        let mut ids = std::collections::BTreeSet::new();
        for entry in CATALOG {
            assert!(ids.insert(entry.id), "duplicate id {}", entry.id);
            assert!(
                entry
                    .id
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'),
                "{} must be a usable profile name",
                entry.id
            );
            assert!(!entry.name.is_empty(), "{} has no name", entry.id);
            assert!(
                !entry.description.is_empty(),
                "{} has no description",
                entry.id
            );
            assert!(
                !entry.executables.is_empty(),
                "{} has no executable",
                entry.id
            );
            assert!(
                entry.install_url.starts_with("https://"),
                "{} must link to official https documentation",
                entry.id
            );
            assert!(!entry.auth.is_empty(), "{} has no auth hint", entry.id);
            for variable in entry.env {
                assert!(
                    !variable.is_empty()
                        && variable
                            .chars()
                            .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_'),
                    "{}: {variable:?} is not an environment variable name",
                    entry.id
                );
            }
        }
    }

    #[test]
    fn ids_are_what_users_ask_for() {
        for id in [
            "claude", "codex", "gemini", "copilot", "cursor", "goose", "opencode", "pi", "qwen",
        ] {
            assert!(find(id).is_some(), "{id} should be in the catalog");
        }
        assert!(find("  codex  ").is_some());
        assert!(find("nope").is_none());
    }

    #[test]
    fn documented_invocations_launch_an_acp_server() {
        let expected = [
            ("claude", &[][..]),
            ("codex", &[][..]),
            ("gemini", &["--acp"][..]),
            ("copilot", &["--acp"][..]),
            ("cursor", &["acp"][..]),
            ("goose", &["acp"][..]),
            ("opencode", &["acp"][..]),
            ("pi", &[][..]),
            ("qwen", &["--acp"][..]),
        ];
        for (id, args) in expected {
            assert_eq!(find(id).unwrap().args, args, "{id} invocation");
        }
    }

    #[test]
    fn platform_specific_arguments_override_the_default() {
        let entry = CatalogEntry {
            platform_args: &[(Platform::Windows, &["--acp", "--windows"])],
            ..CATALOG[0]
        };
        assert_eq!(entry.args_for(Platform::Windows), ["--acp", "--windows"]);
        assert_eq!(entry.args_for(Platform::Linux), CATALOG[0].args);
        assert_eq!(entry.args_for(Platform::MacOs), CATALOG[0].args);
    }

    #[test]
    fn commands_are_matched_by_file_name() {
        let codex = find("codex").unwrap();
        assert!(codex.owns_command("codex-acp"));
        assert!(codex.owns_command("/usr/local/bin/codex-acp"));
        assert!(codex.owns_command("C:\\tools\\codex-acp.exe"));
        assert!(codex.owns_command("codex-acp.cmd"));
        assert!(!codex.owns_command("codex"));
        assert!(!codex.owns_command(""));
    }
}
