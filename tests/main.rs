// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
use std::fs;
use std::process::Command;

#[test]
fn main_rs_is_a_thin_entrypoint() {
    let source = fs::read_to_string("src/main.rs").expect("src/main.rs should exist");
    let lines: Vec<&str> = source.lines().collect();
    assert!(
        lines.len() <= 60,
        "main.rs must stay a thin entrypoint, got {} lines",
        lines.len()
    );
    assert!(
        !source.contains("ratatui::"),
        "main.rs must not import ratatui directly"
    );
    assert!(
        !source.contains("Block"),
        "main.rs must not contain widget logic"
    );
    assert!(
        !source.contains("Paragraph"),
        "main.rs must not contain widget logic"
    );
    assert!(
        source.contains("pmp::app::App"),
        "main.rs must construct App through the library"
    );
    assert!(
        source.contains("pmp::tui::run"),
        "main.rs must delegate to pmp::tui::run"
    );
    assert!(
        source.contains("#[tokio::main"),
        "main.rs must use tokio::main"
    );
    assert!(
        source.contains("std::env::args"),
        "main.rs must read command-line args"
    );
    assert!(
        source.contains("mcp"),
        "main.rs must branch on the mcp subcommand"
    );
    assert!(
        source.contains("pmp::mcp::serve"),
        "main.rs must delegate mcp path to pmp::mcp::serve"
    );
}

#[test]
fn main_rs_injects_the_resolved_configuration() {
    let source = fs::read_to_string("src/main.rs").expect("src/main.rs should exist");
    assert!(
        source.contains("Paths::discover"),
        "main.rs must resolve the XDG paths once, in the composition root"
    );
    assert!(
        source.contains("Config::load"),
        "main.rs must resolve the configuration once, in the composition root"
    );
    assert!(
        source.contains("pmp::cli::open_store(&config, &paths)"),
        "main.rs must open the store through the shared composition helper"
    );
    assert!(
        source.contains("config.mcp.timeout"),
        "main.rs must inject the MCP timeout"
    );
    assert!(
        source.contains("pmp::tui::run(app, &config)"),
        "main.rs must inject the resolved configuration (appearance and agents)"
    );
    assert!(
        source.contains("logging::init"),
        "main.rs must install the file logger for the TUI and the MCP server"
    );
    assert!(
        source.contains("pmp::doctor::run"),
        "main.rs must delegate the doctor subcommand"
    );
}

#[test]
fn paths_module_owns_the_xdg_layout() {
    let source = fs::read_to_string("src/paths.rs").expect("src/paths.rs should exist");
    assert!(
        source.contains("dirs::data_dir"),
        "paths.rs must resolve the XDG data directory"
    );
    assert!(source.contains("pmp.db"), "paths.rs must own pmp.db");
    assert!(
        source.contains("logs"),
        "paths.rs must own the logs directory"
    );
    assert!(
        source.contains("exports_dir"),
        "paths.rs must own the exports directory"
    );
    assert!(
        source.contains("update_check_file"),
        "paths.rs must own the update check cache"
    );
}

#[test]
fn binary_mcp_arg_responds_to_initialize_then_exits_cleanly() {
    let temp_dir = tempfile::tempdir().unwrap();
    let bin_path = env!("CARGO_BIN_EXE_pmp");
    let mut child = Command::new(bin_path)
        .arg("mcp")
        .env("PMP_DATA_DIR", temp_dir.path().join("pmp"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("pmp mcp binary should spawn");

    let stdin = child.stdin.take().expect("stdin should be piped");
    let stdout = child.stdout.take().expect("stdout should be piped");

    let init_request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1.0" }
        }
    });

    let mut writer = stdin;
    std::io::Write::write_all(&mut writer, init_request.to_string().as_bytes()).unwrap();
    std::io::Write::write_all(&mut writer, b"\n").unwrap();
    drop(writer);

    let mut reader = std::io::BufReader::new(stdout);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();

    let response: serde_json::Value = serde_json::from_str(&line).expect("response should be json");
    assert_eq!(response["jsonrpc"], "2.0");
    assert_eq!(response["id"], 1);
    assert!(
        response["result"]["capabilities"]["tools"].is_object(),
        "initialize result should advertise tools capability: {}",
        response
    );
    assert!(
        response["result"]["capabilities"]["prompts"].is_object(),
        "initialize result should advertise prompts capability: {}",
        response
    );
    assert_eq!(
        response["result"]["capabilities"]["prompts"]["listChanged"],
        false
    );

    let status = child.wait().expect("child should exit");
    assert!(status.success(), "pmp mcp should exit cleanly");
    assert!(
        temp_dir.path().join("pmp/logs/pmp.log").is_file(),
        "pmp mcp must create its log file without touching stdout"
    );
}

fn mcp_request(
    writer: &mut impl std::io::Write,
    reader: &mut impl std::io::BufRead,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    });
    writeln!(writer, "{request}").unwrap();
    writer.flush().unwrap();
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).unwrap();
        assert!(read > 0, "MCP server closed before answering {method}");
        let message: serde_json::Value = serde_json::from_str(&line).unwrap();
        if message.get("id") == Some(&serde_json::json!(id)) {
            return message;
        }
    }
}

fn mcp_tool_call(
    writer: &mut impl std::io::Write,
    reader: &mut impl std::io::BufRead,
    id: u64,
    name: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let response = mcp_request(
        writer,
        reader,
        id,
        "tools/call",
        serde_json::json!({ "name": name, "arguments": arguments }),
    );
    assert_ne!(response["result"]["isError"], true, "{response}");
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("{name} should return a text block: {response}"));
    serde_json::from_str(text).unwrap_or_else(|error| panic!("{name}: {error}: {text}"))
}

#[test]
fn binary_mcp_exports_stay_inside_pmp_data_dir() {
    use std::io::Write as _;

    let root = tempfile::tempdir().unwrap();
    let data_dir = root.path().join("custom-pmp");
    let platform_data = root.path().join("platform-data");
    let mut child = Command::new(env!("CARGO_BIN_EXE_pmp"))
        .arg("mcp")
        .env("PMP_DATA_DIR", &data_dir)
        .env("XDG_DATA_HOME", &platform_data)
        .env("XDG_CONFIG_HOME", root.path().join("config"))
        .env("HOME", root.path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("pmp mcp should spawn");
    let mut writer = child.stdin.take().unwrap();
    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
    let initialized = mcp_request(
        &mut writer,
        &mut reader,
        1,
        "initialize",
        serde_json::json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1.0" }
        }),
    );
    assert!(initialized.get("error").is_none(), "{initialized}");
    writeln!(
        writer,
        "{}",
        serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();

    let project = mcp_tool_call(
        &mut writer,
        &mut reader,
        2,
        "create_project",
        serde_json::json!({ "name": "Alpha", "description": "" }),
    );
    let project_id = project["id"].as_i64().unwrap();
    let version = mcp_tool_call(
        &mut writer,
        &mut reader,
        3,
        "create_version",
        serde_json::json!({ "project_id": project_id, "name": "1.0.0" }),
    );
    let version_id = version["id"].as_i64().unwrap();
    let task = mcp_tool_call(
        &mut writer,
        &mut reader,
        4,
        "create_task",
        serde_json::json!({
            "project_id": project_id,
            "version_id": version_id,
            "name": "Done task",
            "context": "",
            "requirements": "",
            "benefits": "",
            "priority": "High"
        }),
    );
    let task_id = task["id"].as_i64().unwrap();
    mcp_tool_call(
        &mut writer,
        &mut reader,
        5,
        "update_task_status",
        serde_json::json!({ "task_id": task_id, "status": "done" }),
    );
    let summary = mcp_tool_call(
        &mut writer,
        &mut reader,
        6,
        "compact_version",
        serde_json::json!({ "version_id": version_id, "summary": "Done" }),
    );
    let summary_id = summary["id"].as_i64().unwrap();

    let summary_export = mcp_tool_call(
        &mut writer,
        &mut reader,
        7,
        "export_version_summary",
        serde_json::json!({ "summary_id": summary_id }),
    );
    let release_export = mcp_tool_call(
        &mut writer,
        &mut reader,
        8,
        "export_release_notes",
        serde_json::json!({ "version_id": version_id }),
    );
    for exported in [summary_export, release_export] {
        let path = std::path::PathBuf::from(exported["path"].as_str().unwrap());
        assert!(
            path.starts_with(&data_dir),
            "{} should live inside {}",
            path.display(),
            data_dir.display()
        );
        assert!(path.is_file(), "{} should exist", path.display());
    }
    assert!(
        !platform_data.join("pmp").exists(),
        "exports must not fall back to the platform data dir"
    );

    drop(writer);
    let status = child.wait().expect("pmp mcp should exit");
    assert!(status.success(), "pmp mcp should exit cleanly");
}

#[test]
fn binary_mcp_help_prints_the_access_flags() {
    let data = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pmp"))
        .args(["mcp", "--help"])
        .env("PMP_DATA_DIR", data.path().join("pmp"))
        .output()
        .expect("pmp mcp --help should spawn");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("pmp mcp"), "{stdout}");
    assert!(stdout.contains("--project <id>"), "{stdout}");
    assert!(stdout.contains("--read-only"), "{stdout}");
}

#[test]
fn binary_mcp_rejects_an_unknown_project_and_unknown_options() {
    let data = tempfile::tempdir().unwrap();
    let missing = Command::new(env!("CARGO_BIN_EXE_pmp"))
        .args(["mcp", "--project", "999"])
        .env("PMP_DATA_DIR", data.path().join("pmp"))
        .output()
        .expect("pmp mcp should spawn");
    assert_eq!(missing.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("project #999 not found"), "{stderr}");

    let bogus = Command::new(env!("CARGO_BIN_EXE_pmp"))
        .args(["mcp", "--bogus"])
        .env("PMP_DATA_DIR", data.path().join("pmp"))
        .output()
        .expect("pmp mcp should spawn");
    assert_eq!(bogus.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&bogus.stderr);
    assert!(stderr.contains("unknown option '--bogus'"), "{stderr}");
    assert!(stderr.contains("Usage:"), "{stderr}");
}

#[test]
fn binary_mcp_read_only_hides_mutations_and_advertises_subscriptions() {
    let temp_dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_pmp"))
        .args(["mcp", "--read-only"])
        .env("PMP_DATA_DIR", temp_dir.path().join("pmp"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("pmp mcp should spawn");

    let mut writer = child.stdin.take().expect("stdin should be piped");
    let stdout = child.stdout.take().expect("stdout should be piped");
    let requests = [
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }),
    ];
    for request in requests {
        let mut line = request.to_string();
        line.push('\n');
        std::io::Write::write_all(&mut writer, line.as_bytes()).unwrap();
    }
    drop(writer);

    let mut reader = std::io::BufReader::new(stdout);
    let mut line = String::new();
    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
    let init: serde_json::Value = serde_json::from_str(&line).unwrap();
    let capabilities = &init["result"]["capabilities"];
    assert_eq!(capabilities["resources"]["listChanged"], true);
    assert_eq!(capabilities["resources"]["subscribe"], true);

    line.clear();
    std::io::BufRead::read_line(&mut reader, &mut line).unwrap();
    let response: serde_json::Value = serde_json::from_str(&line).unwrap();
    let tools = response["result"]["tools"]
        .as_array()
        .expect("tools/list should return an array");
    assert!(tools.iter().any(|tool| tool["name"] == "list_tasks"));
    assert!(!tools.iter().any(|tool| tool["name"] == "create_task"));
    assert!(
        !tools
            .iter()
            .any(|tool| tool["name"] == "update_task_status")
    );
    assert!(!tools.iter().any(|tool| tool["name"] == "create_project"));

    let status = child.wait().expect("child should exit");
    assert!(status.success(), "pmp mcp should exit cleanly");
}

#[test]
fn binary_doctor_reports_the_environment() {
    let data = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let data_dir = data.path().join("pmp");
    let output = Command::new(env!("CARGO_BIN_EXE_pmp"))
        .arg("doctor")
        .env("PMP_DATA_DIR", &data_dir)
        .env("XDG_CONFIG_HOME", config.path())
        .output()
        .expect("pmp doctor should spawn");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "pmp doctor should succeed:\n{stdout}"
    );
    assert!(stdout.starts_with("pmp doctor "), "{stdout}");
    assert!(stdout.contains("version: "), "{stdout}");
    assert!(stdout.contains("pmp.db: "), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "ok    exports: {}",
            data_dir.join("exports").display()
        )),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "ok    update cache: {}",
            data_dir.join("update-check.json").display()
        )),
        "{stdout}"
    );
    assert!(stdout.contains("summary: "), "{stdout}");
}

#[test]
fn binary_doctor_exits_nonzero_when_a_check_fails() {
    let data = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    // A regular file where the data directory belongs makes every probe fail.
    fs::write(data.path().join("pmp"), b"not a directory").unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_pmp"))
        .arg("doctor")
        .env("PMP_DATA_DIR", data.path().join("pmp"))
        .env("XDG_CONFIG_HOME", config.path())
        .output()
        .expect("pmp doctor should spawn");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success(),
        "pmp doctor should fail:\n{stdout}"
    );
    assert!(stdout.contains("fail  data directory"), "{stdout}");
}

#[test]
fn binary_version_arg_prints_version_and_exits_cleanly() {
    let expected = format!("{}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-v"] {
        let output = Command::new(env!("CARGO_BIN_EXE_pmp"))
            .arg(flag)
            .output()
            .expect("pmp version should spawn");
        assert!(output.status.success(), "pmp {flag} should exit cleanly");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            expected,
            "pmp {flag} should print the version"
        );
    }
}

#[test]
fn binary_help_arg_prints_usage_and_exits_cleanly() {
    for flag in ["--help", "-h"] {
        let output = Command::new(env!("CARGO_BIN_EXE_pmp"))
            .arg(flag)
            .output()
            .expect("pmp help should spawn");
        assert!(output.status.success(), "pmp {flag} should exit cleanly");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("pmp - Project Management Program"),
            "pmp {flag} should print the program title"
        );
        assert!(stdout.contains("Usage:"), "pmp {flag} should print usage");
        assert!(
            stdout.contains("Options:"),
            "pmp {flag} should print options"
        );
        assert!(
            stdout.contains("Commands:"),
            "pmp {flag} should print commands"
        );
        assert!(
            stdout.contains("agents"),
            "pmp {flag} should list the agents command"
        );
        assert!(
            stdout.contains("task"),
            "pmp {flag} should list the task command"
        );
    }
}

#[test]
fn binary_invalid_arg_prints_help_and_exits_with_error() {
    let output = Command::new(env!("CARGO_BIN_EXE_pmp"))
        .arg("invalid-arg")
        .output()
        .expect("pmp invalid-arg should spawn");
    assert!(
        !output.status.success(),
        "pmp invalid-arg should exit with an error"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("error:"), "stderr should contain error");
    assert!(
        stderr.contains("Usage:"),
        "stderr should contain usage help"
    );
}

fn config_command(config_home: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_pmp"));
    command
        .env("XDG_CONFIG_HOME", config_home)
        .env("PMP_DATA_DIR", config_home.join("pmp"));
    command
}

#[test]
fn binary_config_round_trips_with_an_isolated_xdg_config_home() {
    let config_home = tempfile::tempdir().unwrap();

    let path = config_command(config_home.path())
        .args(["config", "path"])
        .output()
        .expect("pmp config path should spawn");
    assert!(path.status.success(), "{path:?}");
    let expected = config_home.path().join("pmp/config.toml");
    assert_eq!(
        String::from_utf8_lossy(&path.stdout).trim(),
        expected.display().to_string()
    );

    let set = config_command(config_home.path())
        .args(["config", "set", "logging.level", "debug"])
        .output()
        .expect("pmp config set should spawn");
    assert!(set.status.success(), "{set:?}");
    let text = fs::read_to_string(&expected).expect("config.toml was created");
    assert!(text.contains("level = \"debug\""), "{text}");

    let get = config_command(config_home.path())
        .args(["config", "get", "logging.level"])
        .output()
        .expect("pmp config get should spawn");
    assert!(get.status.success(), "{get:?}");
    assert_eq!(
        String::from_utf8_lossy(&get.stdout).trim(),
        "logging.level = debug (config.toml)"
    );

    let list = config_command(config_home.path())
        .args(["config", "list"])
        .output()
        .expect("pmp config list should spawn");
    assert!(list.status.success(), "{list:?}");
    assert!(String::from_utf8_lossy(&list.stdout).contains("logging.level = debug (config.toml)"));
}

#[test]
fn binary_config_never_prints_or_edits_agent_secrets() {
    let config_home = tempfile::tempdir().unwrap();
    let config_dir = config_home.path().join("pmp");
    fs::create_dir_all(&config_dir).unwrap();
    let config_file = config_dir.join("config.toml");
    fs::write(
        &config_file,
        "[agents.sim]\ncommand = \"sim-acp\"\nenv = { API_KEY = \"super-secret\" }\n",
    )
    .unwrap();

    let list = config_command(config_home.path())
        .args(["config", "list"])
        .output()
        .expect("pmp config list should spawn");
    assert!(list.status.success(), "{list:?}");
    let stdout = String::from_utf8_lossy(&list.stdout);
    assert!(stdout.contains("1 variable(s) (hidden)"), "{stdout}");
    assert!(!stdout.contains("super-secret"), "{stdout}");

    let edit = config_command(config_home.path())
        .args(["config", "set", "agents.sim.env", "API_KEY=other"])
        .output()
        .expect("pmp config set should spawn");
    assert!(!edit.status.success(), "editing secrets must fail");
    assert!(
        String::from_utf8_lossy(&edit.stderr).contains("contains secrets"),
        "{edit:?}"
    );
    assert_eq!(
        fs::read_to_string(&config_file).unwrap(),
        "[agents.sim]\ncommand = \"sim-acp\"\nenv = { API_KEY = \"super-secret\" }\n"
    );
}

#[test]
fn binary_config_help_lists_the_commands() {
    let config_home = tempfile::tempdir().unwrap();
    let output = config_command(config_home.path())
        .args(["config", "--help"])
        .output()
        .expect("pmp config --help should spawn");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    for command in ["list", "path", "get", "set", "reset"] {
        assert!(stdout.contains(command), "missing {command} in:\n{stdout}");
    }
}

#[test]
fn binary_agents_help_lists_the_test_subcommand() {
    let config_home = tempfile::tempdir().unwrap();
    let output = config_command(config_home.path())
        .args(["agents", "--help"])
        .output()
        .expect("pmp agents --help should spawn");
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Usage: pmp agents"), "{stdout}");
    for command in ["setup", "test [PROFILE]"] {
        assert!(
            stdout.contains(command),
            "the help must match the real subcommands, missing {command}:\n{stdout}"
        );
    }
    assert!(stdout.contains("Exit codes:"), "{stdout}");
}

#[test]
fn binary_agents_test_without_profiles_explains_the_setup() {
    let config_home = tempfile::tempdir().unwrap();
    let output = config_command(config_home.path())
        .args(["agents", "test"])
        .output()
        .expect("pmp agents test should spawn");

    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no agent profiles are configured"),
        "{stderr}"
    );
    assert!(stderr.contains("pmp agents setup"), "{stderr}");
}

#[test]
fn binary_agents_test_reports_a_missing_executable_without_secrets() {
    let config_home = tempfile::tempdir().unwrap();
    let config_dir = config_home.path().join("pmp");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        "[agents.missing]\ncommand = \"pmp-agent-that-does-not-exist\"\n\
         env = { API_KEY = \"super-secret\" }\n",
    )
    .unwrap();

    let output = config_command(config_home.path())
        .args(["agents", "test"])
        .output()
        .expect("pmp agents test should spawn");

    assert!(!output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("was not found in PATH"), "{stderr}");
    assert!(
        stdout.contains("1 profile(s) tested: 0 ok, 1 failed"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("super-secret") && !stderr.contains("super-secret"),
        "credentials must never be printed:\n{stdout}\n{stderr}"
    );
}

fn agents_setup(config_home: &std::path::Path, args: &[&str]) -> Command {
    let mut command = config_command(config_home);
    command.arg("agents").arg("setup").args(args);
    command
}

#[test]
fn binary_agents_setup_writes_a_catalog_profile_non_interactively() {
    let config_home = tempfile::tempdir().unwrap();
    let output = agents_setup(config_home.path(), &["--agent", "codex", "--yes"])
        .output()
        .expect("pmp agents setup should spawn");

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Created profile 'codex'"), "{stdout}");
    assert!(stdout.contains("pmp agents test codex"), "{stdout}");

    let config_file = config_home.path().join("pmp/config.toml");
    let text = fs::read_to_string(&config_file).expect("config.toml was created");
    assert!(text.contains("[agents.codex]"), "{text}");
    assert!(text.contains("command = \"codex-acp\""), "{text}");
}

#[test]
fn binary_agents_setup_is_idempotent_and_dry_run_writes_nothing() {
    let config_home = tempfile::tempdir().unwrap();
    let config_file = config_home.path().join("pmp/config.toml");

    let dry = agents_setup(config_home.path(), &["--agent", "codex", "--dry-run"])
        .output()
        .expect("pmp agents setup should spawn");
    assert!(dry.status.success(), "{dry:?}");
    assert!(!config_file.exists(), "a dry run must not write");
    assert!(
        String::from_utf8_lossy(&dry.stdout).contains("dry run: nothing written"),
        "{dry:?}"
    );

    let first = agents_setup(config_home.path(), &["--agent", "codex", "--yes"])
        .output()
        .expect("pmp agents setup should spawn");
    assert!(first.status.success(), "{first:?}");
    let written = fs::read_to_string(&config_file).unwrap();
    let edited = format!("{written}# added by hand\n");
    fs::write(&config_file, &edited).unwrap();

    let second = agents_setup(config_home.path(), &["--agent", "codex", "--yes"])
        .output()
        .expect("pmp agents setup should spawn");
    assert!(second.status.success(), "{second:?}");
    assert!(
        String::from_utf8_lossy(&second.stdout).contains("already configured"),
        "{second:?}"
    );
    assert_eq!(fs::read_to_string(&config_file).unwrap(), edited);
}

#[test]
fn binary_agents_setup_requires_parameters_without_a_terminal() {
    let config_home = tempfile::tempdir().unwrap();
    let output = agents_setup(config_home.path(), &["--yes"])
        .output()
        .expect("pmp agents setup should spawn");

    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--agent <id>"), "{stderr}");
    assert!(
        !config_home.path().join("pmp/config.toml").exists(),
        "nothing may be written"
    );
}

#[test]
fn binary_agents_setup_creates_a_custom_profile() {
    let config_home = tempfile::tempdir().unwrap();
    let output = agents_setup(
        config_home.path(),
        &[
            "--agent",
            "custom",
            "--name",
            "reviewer",
            "--command",
            "/usr/bin/reviewer",
            "--args",
            "[\"--acp\"]",
            "--yes",
        ],
    )
    .output()
    .expect("pmp agents setup should spawn");

    assert!(output.status.success(), "{output:?}");
    let text = fs::read_to_string(config_home.path().join("pmp/config.toml"))
        .expect("config.toml was created");
    assert!(text.contains("[agents.reviewer]"), "{text}");
    assert!(text.contains("command = \"/usr/bin/reviewer\""), "{text}");
}

#[cfg(unix)]
fn acp_reply_script(dir: &std::path::Path, name: &str, reply: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join(name);
    let text = format!(
        "#!/bin/sh\nwhile IFS= read -r line; do\n  \
         id=$(printf '%s\\n' \"$line\" | sed -n 's/.*\"id\":\\([0-9][0-9]*\\).*/\\1/p')\n  \
         case \"$line\" in\n    *'\"method\":\"initialize\"'*)\n      \
         printf '{reply}\\n' \"$id\"\n      ;;\n  esac\ndone\n"
    );
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn binary_agents_setup_verifies_the_written_profile_end_to_end() {
    let config_home = tempfile::tempdir().unwrap();
    let config_file = config_home.path().join("pmp/config.toml");
    let agent = acp_reply_script(
        config_home.path(),
        "fake-acp",
        r#"{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":1,"agentInfo":{"name":"fake","version":"1.2.3"}}}"#,
    );
    let args = [
        "--agent",
        "custom",
        "--name",
        "fake",
        "--command",
        &agent.display().to_string(),
        "--args",
        "[]",
        "--yes",
    ];

    let first = agents_setup(config_home.path(), &args)
        .output()
        .expect("pmp agents setup should spawn");

    assert!(first.status.success(), "{first:?}");
    let stdout = String::from_utf8_lossy(&first.stdout);
    assert!(
        stdout.contains("ACP check: ok - fake 1.2.3 (ACP v1)"),
        "{stdout}"
    );
    assert!(stdout.contains("Summary:"), "{stdout}");
    assert!(
        stdout.contains(&format!("file: {}", config_file.display())),
        "{stdout}"
    );
    assert!(stdout.contains("press 'i' on a task"), "{stdout}");
    assert!(
        fs::read_to_string(&config_file)
            .unwrap()
            .contains("[agents.fake]")
    );

    let second = agents_setup(config_home.path(), &args)
        .output()
        .expect("pmp agents setup should spawn");
    assert!(second.status.success(), "{second:?}");
    let stdout = String::from_utf8_lossy(&second.stdout);
    assert!(stdout.contains("already configured"), "{stdout}");
    assert!(
        !stdout.contains("ACP check"),
        "an unchanged profile is not verified again:\n{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn binary_agents_setup_keeps_the_profile_when_the_handshake_fails() {
    let config_home = tempfile::tempdir().unwrap();
    let config_file = config_home.path().join("pmp/config.toml");

    let output = agents_setup(
        config_home.path(),
        &[
            "--agent",
            "custom",
            "--name",
            "broken",
            "--command",
            "/bin/false",
            "--args",
            "[]",
            "--yes",
        ],
    )
    .output()
    .expect("pmp agents setup should spawn");

    assert!(
        output.status.success(),
        "a saved profile stays saved: {output:?}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("ACP check: failed"), "{stdout}");
    assert!(stdout.contains("The profile was saved"), "{stdout}");
    assert!(
        fs::read_to_string(&config_file)
            .unwrap()
            .contains("[agents.broken]")
    );
}

#[test]
fn binary_agents_setup_dry_run_does_not_verify_or_write() {
    let config_home = tempfile::tempdir().unwrap();

    let output = agents_setup(
        config_home.path(),
        &[
            "--agent",
            "custom",
            "--name",
            "fake",
            "--command",
            "/bin/false",
            "--args",
            "[]",
            "--dry-run",
        ],
    )
    .output()
    .expect("pmp agents setup should spawn");

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("ACP check"), "{stdout}");
    assert!(
        !config_home.path().join("pmp/config.toml").exists(),
        "a dry run must not write"
    );
}

#[cfg(unix)]
#[test]
fn binary_agents_setup_verification_never_prints_secrets() {
    let config_home = tempfile::tempdir().unwrap();
    let config_dir = config_home.path().join("pmp");
    fs::create_dir_all(&config_dir).unwrap();
    let config_file = config_dir.join("config.toml");
    fs::write(
        &config_file,
        "[agents.fake]\ncommand = \"old\"\nenv = { API_KEY = \"super-secret\" }\n",
    )
    .unwrap();
    let agent = acp_reply_script(
        config_home.path(),
        "secret-acp",
        r#"{"jsonrpc":"2.0","id":%s,"error":{"code":-32603,"message":"login failed for super-secret"}}"#,
    );

    let output = agents_setup(
        config_home.path(),
        &[
            "--agent",
            "custom",
            "--name",
            "fake",
            "--command",
            &agent.display().to_string(),
            "--args",
            "[]",
            "--yes",
        ],
    )
    .output()
    .expect("pmp agents setup should spawn");

    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("ACP check: failed"), "{stdout}");
    assert!(
        stdout.contains("***"),
        "the credential is redacted: {stdout}"
    );
    assert!(
        !stdout.contains("super-secret") && !stderr.contains("super-secret"),
        "credentials must never be printed:\n{stdout}\n{stderr}"
    );
    let text = fs::read_to_string(&config_file).unwrap();
    assert!(text.contains("command = "), "{text}");
    assert!(
        text.contains("API_KEY = \"super-secret\""),
        "the existing env is preserved:\n{text}"
    );
}

/// Real subcommands the binary dispatches on, scanned from `src/main.rs`.
///
/// The `pmp` match arms look like `Some("doctor") => …` (and
/// `Some("-v" | "--version")`); flags (`-…`) are not subcommands, and the
/// `Some(arg)` catch-all is not a literal.
fn real_subcommands(main_source: &str) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let marker = "Some(\"";
    let mut rest = main_source;
    while let Some(index) = rest.find(marker) {
        let mut parts = &rest[index + marker.len()..];
        while let Some(end) = parts.find('"') {
            let literal = &parts[..end];
            if !literal.starts_with('-') {
                out.insert(literal.to_string());
            }
            let tail = parts[end + 1..].trim_start();
            if let Some(after_pipe) = tail.strip_prefix('|') {
                let after_pipe = after_pipe.trim_start();
                if let Some(stripped) = after_pipe.strip_prefix('"') {
                    parts = stripped;
                    continue;
                }
            }
            break;
        }
        rest = &rest[index + marker.len()..];
    }
    out
}

/// Subcommands listed in help.txt's `Commands:` section (not `Subcommands:`,
/// which documents sub-subcommands), first token per line; `(no command)`
/// is not a subcommand.
fn documented_commands(help: &str) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let mut in_commands = false;
    for line in help.lines() {
        let trimmed = line.trim_end();
        if trimmed.trim() == "Commands:" {
            in_commands = true;
            continue;
        }
        if !in_commands {
            continue;
        }
        if trimmed.trim().is_empty() {
            break;
        }
        if !line.starts_with(char::is_whitespace) {
            break;
        }
        let first = trimmed.split_whitespace().next().unwrap_or("");
        if first.is_empty() || first.starts_with('(') {
            continue;
        }
        out.insert(first.to_string());
    }
    out
}

#[test]
fn help_txt_matches_the_real_subcommands_of_the_binary() {
    let main_source = fs::read_to_string("src/main.rs").expect("src/main.rs should exist");
    let help = fs::read_to_string("help.txt").expect("help.txt should exist");

    let real = real_subcommands(&main_source);
    let documented = documented_commands(&help);

    assert!(
        real.contains("mcp")
            && real.contains("agents")
            && real.contains("task")
            && real.contains("config")
            && real.contains("snapshot")
            && real.contains("doctor"),
        "scanner failed to find the real subcommands in main.rs: {real:?}"
    );
    assert!(
        help.contains("(no command)"),
        "help.txt must document that no command starts the TUI"
    );

    let missing_from_help: Vec<_> = real.difference(&documented).collect();
    assert!(
        missing_from_help.is_empty(),
        "real subcommands missing from help.txt Commands: {missing_from_help:?}\nhelp.txt lists {documented:?}"
    );
    let not_real: Vec<_> = documented.difference(&real).collect();
    assert!(
        not_real.is_empty(),
        "help.txt lists subcommands the binary does not dispatch: {not_real:?}\nreal: {real:?}"
    );

    // `pmp <subcommand>` on a sandboxed home must never be rejected as an
    // unknown top-level command; `--help`/handshake details are per-subcommand.
    let sandbox = tempfile::tempdir().unwrap();
    for command in &documented {
        let output = Command::new(env!("CARGO_BIN_EXE_pmp"))
            .arg(command)
            .arg("--help")
            .env("XDG_CONFIG_HOME", sandbox.path().join("config"))
            .env("PMP_DATA_DIR", sandbox.path().join("data").join("pmp"))
            .env("HOME", sandbox.path())
            .output()
            .expect("pmp subcommand should spawn");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            !combined.contains("unknown argument"),
            "documented subcommand '{command}' is not accepted by the binary:\n{combined}"
        );
    }
}
