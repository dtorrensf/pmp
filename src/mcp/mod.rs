// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
pub mod cli;
pub mod server;

pub use cli::{HELP, McpOptions, parse_args};
pub use server::{PmpServer, serve};
