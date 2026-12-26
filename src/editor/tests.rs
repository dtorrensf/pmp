// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::ffi::OsStr;
use std::path::Path;

use super::{EditorError, command, open_directory, validate};
use crate::config::EditorConfig;

fn editor(command: &str, args: &[&str]) -> EditorConfig {
    EditorConfig {
        command: Some(command.to_string()),
        args: args.iter().map(|arg| arg.to_string()).collect(),
    }
}

#[test]
fn missing_configuration_explains_how_to_set_it() {
    let dir = tempfile::tempdir().unwrap();
    let error = validate(&EditorConfig::default(), dir.path()).unwrap_err();
    assert!(matches!(error, EditorError::NotConfigured));
    let message = error.to_string();
    assert!(message.contains("editor.command"), "{message}");
    assert!(message.contains("PMP_EDITOR"), "{message}");
    assert!(message.contains("VISUAL"), "{message}");
    assert!(message.contains("EDITOR"), "{message}");
}

#[test]
fn validates_that_the_target_exists_and_is_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let editor = editor("true", &[]);
    let missing = dir.path().join("missing");
    assert!(matches!(
        validate(&editor, &missing),
        Err(EditorError::Missing(_))
    ));

    let file = dir.path().join("file.txt");
    std::fs::write(&file, "x").unwrap();
    let error = validate(&editor, &file).unwrap_err();
    assert!(matches!(error, EditorError::NotDirectory(_)), "{error}");
    assert!(error.to_string().contains("not a directory"), "{error}");

    validate(&editor, dir.path()).unwrap();
}

#[test]
fn command_passes_configured_args_and_directory_as_the_final_argument() {
    let dir = tempfile::tempdir().unwrap();
    let cmd = command(&editor("nvim", &["-f", "--clean"]), dir.path()).unwrap();
    assert_eq!(cmd.get_program(), OsStr::new("nvim"));
    let args: Vec<&OsStr> = cmd.get_args().collect();
    assert_eq!(args.len(), 3);
    assert_eq!(args[0], OsStr::new("-f"));
    assert_eq!(args[1], OsStr::new("--clean"));
    assert_eq!(args[2], dir.path().as_os_str());
}

#[test]
fn a_missing_command_is_reported_with_actionable_advice() {
    let dir = tempfile::tempdir().unwrap();
    let error =
        open_directory(&editor("pmp-editor-that-does-not-exist", &[]), dir.path()).unwrap_err();
    assert!(matches!(error, EditorError::Spawn { .. }), "{error}");
    let message = error.to_string();
    assert!(message.contains("cannot launch editor"), "{message}");
    assert!(message.contains("PMP_EDITOR"), "{message}");
}

#[cfg(unix)]
#[test]
fn a_nonzero_exit_is_reported_as_a_failed_editor() {
    let dir = tempfile::tempdir().unwrap();
    let error = open_directory(&editor("sh", &["-c", "exit 7"]), dir.path()).unwrap_err();
    match &error {
        EditorError::Failed { command, status } => {
            assert_eq!(command, "sh");
            assert_eq!(status.code(), Some(7));
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(error.to_string().contains("failed"), "{error}");
}

#[cfg(unix)]
#[test]
fn a_successful_editor_receives_the_directory_last() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("args.txt");
    let script = dir.path().join("record.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n",
            output.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let project = dir.path().join("project");
    std::fs::create_dir(&project).unwrap();

    open_directory(
        &editor(script.to_str().unwrap(), &["--wait"]),
        Path::new(&project),
    )
    .unwrap();

    let recorded = std::fs::read_to_string(&output).unwrap();
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(lines, vec!["--wait", project.to_str().unwrap()]);
}
