// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
use std::sync::Arc;

use anyhow::Context;
use pmp::app::App;
use pmp::config::Config;
use pmp::db::sqlite::SqliteRepository;
use pmp::paths::Paths;
const HELP: &str = include_str!("../help.txt");

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    // Composition root: files and environment are read once, then injected.
    let config = Config::load();
    match args.get(1).map(String::as_str) {
        Some("-v" | "--version") => println!("{}", env!("CARGO_PKG_VERSION")),
        Some("-h" | "--help") => println!("{}", HELP),
        Some("doctor") => std::process::exit(pmp::doctor::run(&config)),
        Some("config") => std::process::exit(pmp::config_cli::run(&args[2..])),
        Some("agents") => std::process::exit(pmp::agents_cli::run(&config, &args[2..]).await),
        Some("snapshot") => std::process::exit(pmp::snapshot_cli::run(&args[2..])),
        Some("release-notes") => std::process::exit(pmp::release_cli::run(&args[2..])),
        Some("task") => std::process::exit(pmp::task_cli::run(&config, &args[2..]).await),
        Some("mcp") => {
            let paths = Paths::discover()?;
            pmp::logging::init(&config.logging, &paths.logs_dir);
            let repo = open_repo(&config, &paths)?;
            pmp::mcp::serve(&args[2..], repo, config.mcp.timeout, paths.exports_dir).await?
        }
        Some(arg) => {
            eprintln!("error: unknown argument '{}'\n\n{}", arg, HELP);
            std::process::exit(1);
        }
        None => {
            let paths = Paths::discover()?;
            pmp::logging::init(&config.logging, &paths.logs_dir);
            let mut app = App::new(open_repo(&config, &paths)?);
            app.set_default_working_dir(
                std::env::current_dir()
                    .ok()
                    .map(|dir| dir.to_string_lossy().into_owned()),
            );
            let version = env!("CARGO_PKG_VERSION");
            let update = pmp::update::spawn_check(version, paths.update_check_file.clone());
            app.set_pending_update(update);
            app.set_runtime_paths(&paths);
            pmp::tui::run(app, &config).await?
        }
    }
    Ok(())
}

fn open_repo(config: &Config, paths: &Paths) -> anyhow::Result<Arc<SqliteRepository>> {
    paths.ensure_data_dir().context("create data directory")?;
    let repo = SqliteRepository::open_with(&paths.db_path, config.database.busy)?;
    Ok(Arc::new(repo))
}
