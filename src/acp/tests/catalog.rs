// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Detection of ACP agents: the catalog entries, the injected `PATH` and the
//! configured profiles, with no dependency on what is installed on the machine.

use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::acp::catalog::{self, Platform, State};
use crate::config::Config;

fn config(toml: &str) -> Config {
    Config::from_sources(Some(toml), None, |_| None)
}

fn empty_config() -> Config {
    config("")
}

fn sandbox() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    (dir, bin)
}

fn install(bin: &Path, name: &str) {
    let path = bin.join(name);
    std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
    make_executable(&path);
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) {}

fn detection(config: &Config, path: &Path, id: &str) -> catalog::Detection {
    catalog::detect_with(config, Some(path.as_os_str()))
        .into_iter()
        .find(|detection| detection.entry.id == id)
        .expect("catalog entries are all detected")
}

#[test]
fn detection_reports_every_state() {
    let (_dir, bin) = sandbox();
    install(&bin, "codex-acp");
    install(&bin, "goose");
    let config = config(
        r#"
[agents.codex]
command = "codex-acp"

[agents.qwen]
command = "qwen"
args = ["--acp"]
"#,
    );

    let detected = catalog::detect_with(&config, Some(bin.as_os_str()));

    assert_eq!(detected.len(), catalog::CATALOG.len());
    let by_id = |id: &str| {
        detected
            .iter()
            .find(|detection| detection.entry.id == id)
            .unwrap()
    };
    assert_eq!(by_id("codex").state(), State::InstalledAndConfigured);
    assert_eq!(by_id("codex").profiles, ["codex".to_string()]);
    assert_eq!(by_id("goose").state(), State::InstalledWithoutProfile);
    assert_eq!(by_id("qwen").state(), State::ConfiguredWithoutExecutable);
    assert_eq!(by_id("opencode").state(), State::NotInstalled);
}

#[test]
fn an_empty_path_means_nothing_is_installed() {
    let config = empty_config();
    let detected = catalog::detect_with(&config, None);
    assert!(
        detected
            .iter()
            .all(|detection| detection.state() == State::NotInstalled),
        "{detected:?}"
    );
}

#[test]
fn a_profile_is_matched_by_its_command_even_when_renamed() {
    let (_dir, bin) = sandbox();
    install(&bin, "gemini");
    install(&bin, "cursor-agent");
    let config = config(
        r#"
[agents.gemini-work]
command = "/opt/tools/gemini"
args = ["--acp"]

[agents.cursor]
command = "/opt/tools/cursor-agent"
args = ["acp"]
"#,
    );

    // The command path is explicit, so it does not need PATH, but its file name
    // still ties the profile to the catalog entry.
    let gemini = detection(&config, bin.as_path(), "gemini");
    assert_eq!(gemini.state(), State::InstalledAndConfigured);
    assert_eq!(gemini.profiles, ["gemini-work".to_string()]);
    assert_eq!(gemini.binary, Some(bin.join("gemini")));

    let cursor = detection(&config, bin.as_path(), "cursor");
    assert_eq!(cursor.state(), State::InstalledAndConfigured);
    assert_eq!(cursor.profiles, ["cursor".to_string()]);
}

#[test]
fn a_profile_named_after_the_entry_is_matched_even_with_a_wrapper_command() {
    let config = config(
        r#"
[agents.codex]
command = "my-codex-wrapper"
"#,
    );

    let detected = detection(&config, Path::new("/nonexistent"), "codex");

    assert_eq!(detected.state(), State::ConfiguredWithoutExecutable);
    assert_eq!(detected.profiles, ["codex".to_string()]);
    assert_eq!(detected.binary, None);
}

#[test]
fn custom_profiles_are_the_ones_the_catalog_does_not_know() {
    let config = config(
        r#"
[agents.codex]
command = "codex-acp"

[agents.my-agent]
command = "my-agent --acp"

[agents.gemini]
command = "wrapped-gemini"
"#,
    );

    // `codex` matches by name and command, `gemini` by name; only `my-agent`
    // is custom.
    assert_eq!(catalog::custom_profiles(&config), ["my-agent"]);
}

#[test]
fn detection_never_runs_the_executable() {
    let (dir, bin) = sandbox();
    let marker = dir.path().join("ran");
    let path = bin.join("opencode");
    std::fs::write(&path, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
    make_executable(&path);

    let _ = catalog::detect_with(&empty_config(), Some(bin.as_os_str()));

    assert!(
        !marker.exists(),
        "detection must only look at the filesystem"
    );
}

#[test]
fn the_current_platform_is_one_of_the_known_ones() {
    assert!(matches!(
        Platform::current(),
        Platform::Linux | Platform::MacOs | Platform::Windows | Platform::Other
    ));
}
