// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for the reusable `config.toml` editor, exercised against temporary
//! config files.

use std::path::{Path, PathBuf};

use tempfile::TempDir;

use super::{Change, Existing, Profile, plan_agent_profile, upsert_agent_profile};

fn sandbox() -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let config_file = dir.path().join("pmp").join("config.toml");
    (dir, config_file)
}

fn write(config_file: &Path, text: &str) {
    std::fs::create_dir_all(config_file.parent().unwrap()).unwrap();
    std::fs::write(config_file, text).unwrap();
}

fn read(config_file: &Path) -> String {
    std::fs::read_to_string(config_file).unwrap()
}

fn profile(name: &str, command: &str, args: &[&str]) -> Profile {
    Profile::new(
        name,
        command,
        args.iter().map(|arg| arg.to_string()).collect(),
    )
    .expect("a valid profile")
}

#[test]
fn creates_the_profile_and_preserves_comments_and_other_sections() {
    let (_dir, config_file) = sandbox();

    let change = upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &["--stdio"]),
        Existing::Replace,
    )
    .expect("the profile should be written");

    assert_eq!(change, Change::Created);
    let text = read(&config_file);
    assert!(text.contains("[agents.sim]"), "{text}");
    assert!(text.contains("command = \"sim-acp\""), "{text}");
    assert!(text.contains("args = [\"--stdio\"]"), "{text}");
    assert!(
        !text.contains("[agents]\n"),
        "the intermediate table must stay implicit:\n{text}"
    );
}

#[test]
fn creates_missing_directories_and_keeps_the_rest_of_the_file() {
    let (_dir, config_file) = sandbox();
    assert!(!config_file.exists());
    write(&config_file, "# keep me\n[mcp]\ntimeout_secs = 12\n");

    upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &[]),
        Existing::Replace,
    )
    .expect("the profile should be written");

    let text = read(&config_file);
    assert!(text.contains("# keep me"), "{text}");
    assert!(text.contains("timeout_secs = 12"), "{text}");
    assert!(text.contains("[agents.sim]"), "{text}");
}

#[test]
fn updates_only_command_and_args_and_keeps_env_on_disk() {
    let (_dir, config_file) = sandbox();
    write(
        &config_file,
        "[agents.sim]\ncommand = \"old\"\nargs = [\"-x\"]\n\
         env = { API_KEY = \"super-secret\", REGION = \"eu\" }\n",
    );

    let plan = plan_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &["--stdio"]),
        Existing::Replace,
    )
    .expect("the profile should be planned");

    assert_eq!(plan.change(), Change::Updated);
    assert!(
        !plan.preview().contains("super-secret"),
        "the preview must not expose env values:\n{}",
        plan.preview()
    );
    assert!(!plan.preview().contains("API_KEY"), "{}", plan.preview());
    plan.commit().expect("the profile should be written");

    let text = read(&config_file);
    assert!(text.contains("command = \"sim-acp\""), "{text}");
    assert!(text.contains("args = [\"--stdio\"]"), "{text}");
    assert!(text.contains("API_KEY = \"super-secret\""), "{text}");
    assert!(text.contains("REGION = \"eu\""), "{text}");
}

#[test]
fn a_second_identical_write_is_a_no_op() {
    let (_dir, config_file) = sandbox();
    let first = upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &["--stdio"]),
        Existing::Replace,
    )
    .expect("the profile should be written");
    assert_eq!(first, Change::Created);

    // A manual edit that a rewrite would lose: only the unchanged plan keeps it.
    let edited = format!("{}# added by hand\n", read(&config_file));
    std::fs::write(&config_file, &edited).unwrap();

    let second = upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &["--stdio"]),
        Existing::Reject,
    )
    .expect("an identical profile is not a conflict");

    assert_eq!(second, Change::Unchanged);
    assert_eq!(read(&config_file), edited);
}

#[test]
fn a_missing_args_key_counts_as_an_empty_list() {
    let (_dir, config_file) = sandbox();
    write(&config_file, "[agents.sim]\ncommand = \"sim-acp\"\n");

    let change = upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &[]),
        Existing::Reject,
    )
    .expect("no conflict");

    assert_eq!(change, Change::Unchanged);
    assert_eq!(read(&config_file), "[agents.sim]\ncommand = \"sim-acp\"\n");
}

#[test]
fn replacing_with_empty_args_removes_the_key() {
    let (_dir, config_file) = sandbox();
    write(
        &config_file,
        "[agents.sim]\ncommand = \"sim-acp\"\nargs = [\"--stdio\"]\n",
    );

    upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &[]),
        Existing::Replace,
    )
    .expect("the profile should be written");

    let text = read(&config_file);
    assert!(!text.contains("args"), "{text}");
}

#[test]
fn dry_run_renders_the_section_without_touching_disk() {
    let (_dir, config_file) = sandbox();

    let plan = plan_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &["--stdio"]),
        Existing::Replace,
    )
    .expect("the profile should be planned");

    assert_eq!(plan.change(), Change::Created);
    assert_eq!(plan.path(), config_file.as_path());
    assert!(!config_file.exists(), "planning must not create the file");
    let preview = plan.preview();
    assert!(preview.contains("[agents.sim]"), "{preview}");
    assert!(preview.contains("command = \"sim-acp\""), "{preview}");
    assert!(preview.contains("args = [\"--stdio\"]"), "{preview}");
}

#[test]
fn conflicts_can_be_rejected_preserved_or_replaced() {
    let (_dir, config_file) = sandbox();
    let original = "[agents.sim]\ncommand = \"old\"\nargs = [\"-x\"]\n";
    write(&config_file, original);

    let rejected = plan_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &[]),
        Existing::Reject,
    );
    let error = rejected.expect_err("a differing profile is a conflict");
    assert!(error.contains("'sim'"), "{error}");
    assert!(error.contains("already exists"), "{error}");
    // The value is quoted in TOML and a path never is, so this cannot trip on a
    // directory whose name happens to contain it (macOS uses `/var/folders/...`).
    assert!(
        !error.contains("\"old\""),
        "the conflict must not echo values:\n{error}"
    );
    assert_eq!(read(&config_file), original);

    let preserved = upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &[]),
        Existing::Preserve,
    )
    .expect("preserve is not an error");
    assert_eq!(preserved, Change::Skipped);
    assert_eq!(read(&config_file), original);

    let replaced = upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &[]),
        Existing::Replace,
    )
    .expect("replace is allowed");
    assert_eq!(replaced, Change::Updated);
    assert!(read(&config_file).contains("command = \"sim-acp\""));
}

#[test]
fn an_invalid_existing_args_array_is_not_a_match() {
    let (_dir, config_file) = sandbox();
    write(
        &config_file,
        "[agents.sim]\ncommand = \"sim-acp\"\nargs = [1, 2]\n",
    );

    let change = upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &[]),
        Existing::Replace,
    )
    .expect("the profile should be written");

    assert_eq!(change, Change::Updated);
    let text = read(&config_file);
    assert!(!text.contains("args"), "{text}");
}

#[test]
fn malformed_toml_is_rejected_and_left_untouched() {
    let (_dir, config_file) = sandbox();
    let broken = "[mcp\ntimeout_secs = 1\n";
    write(&config_file, broken);

    let error = upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &[]),
        Existing::Replace,
    )
    .expect_err("malformed TOML must be rejected");

    assert!(error.contains("not valid TOML"), "{error}");
    assert_eq!(read(&config_file), broken);
}

#[test]
fn incompatible_structures_are_rejected() {
    let (_dir, config_file) = sandbox();
    for (text, culprit) in [
        ("agents = \"nope\"\n", "'agents'"),
        ("[agents]\nsim = \"nope\"\n", "'agents.sim'"),
        ("agents = { sim = { command = \"x\" } }\n", "'agents'"),
    ] {
        write(&config_file, text);
        let error = upsert_agent_profile(
            &config_file,
            profile("sim", "sim-acp", &[]),
            Existing::Replace,
        )
        .expect_err("incompatible structure must be rejected");
        assert!(
            error.contains(culprit),
            "expected {culprit:?} in {error:?} for {text:?}"
        );
        assert_eq!(read(&config_file), text, "nothing must be written");
    }
}

#[cfg(unix)]
#[test]
fn a_symlinked_config_is_updated_through_the_link() {
    let (dir, config_file) = sandbox();
    let real = dir.path().join("dotfiles").join("pmp.toml");
    write(&real, "# managed by stow\n[mcp]\ntimeout_secs = 10\n");
    std::fs::create_dir_all(config_file.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, &config_file).unwrap();

    let plan = plan_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &[]),
        Existing::Replace,
    )
    .expect("the profile should be planned");
    assert_eq!(plan.target(), real.as_path());
    plan.commit().expect("the profile should be written");

    let metadata = std::fs::symlink_metadata(&config_file).unwrap();
    assert!(
        metadata.file_type().is_symlink(),
        "the symlink must be kept"
    );
    let text = read(&real);
    assert!(text.contains("# managed by stow"), "{text}");
    assert!(text.contains("command = \"sim-acp\""), "{text}");
}

#[cfg(unix)]
#[test]
fn a_dangling_symlink_is_followed() {
    let (dir, config_file) = sandbox();
    let real = dir.path().join("dotfiles").join("pmp.toml");
    std::fs::create_dir_all(config_file.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&real, &config_file).unwrap();

    upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &[]),
        Existing::Replace,
    )
    .expect("the profile should be written");

    assert!(real.exists(), "the link target should be created");
    assert!(
        std::fs::symlink_metadata(&config_file)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[cfg(unix)]
#[test]
fn writing_preserves_the_file_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, config_file) = sandbox();
    write(&config_file, "[mcp]\ntimeout_secs = 10\n");
    std::fs::set_permissions(&config_file, std::fs::Permissions::from_mode(0o600)).unwrap();

    upsert_agent_profile(
        &config_file,
        profile("sim", "sim-acp", &[]),
        Existing::Replace,
    )
    .expect("the profile should be written");

    let mode = std::fs::metadata(&config_file)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600, "permissions must not be widened");
}

#[test]
fn profiles_are_validated_before_anything_is_written() {
    for name in ["", "two words", "dot.name", "emoji-😀"] {
        assert!(
            Profile::new(name, "sim-acp", Vec::new()).is_err(),
            "{name:?} should be rejected"
        );
    }
    assert!(Profile::new("sim-2_x", "  sim-acp  ", Vec::new()).is_ok());
    let error = Profile::new("sim", "   ", Vec::new()).expect_err("an empty command is invalid");
    assert!(error.contains("cannot be empty"), "{error}");
}

#[test]
fn args_are_parsed_like_pmp_config() {
    assert_eq!(
        super::parse_args("[\"--stdio\", \"-x\"]").unwrap(),
        vec!["--stdio".to_string(), "-x".to_string()]
    );
    assert_eq!(super::parse_args("[]").unwrap(), Vec::<String>::new());
    assert!(super::parse_args("\"--stdio\"").is_err());
    assert!(super::parse_args("[1]").is_err());
    assert!(super::parse_args("not toml").is_err());
}

#[test]
fn the_profile_is_normalized() {
    let profile = Profile::new("sim", "  sim-acp  ", vec!["--stdio".to_string()]).unwrap();
    assert_eq!(profile.command(), "sim-acp");
    assert_eq!(profile.args(), ["--stdio".to_string()]);
    assert_eq!(profile.name(), "sim");
}
