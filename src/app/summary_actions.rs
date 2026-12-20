// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Version summary use cases: exporting a compacted summary to Markdown.

use std::path::Path;

use crate::application::summaries;
use crate::db::repository::Repository;
use crate::domain::error::AppError;

use super::outcome::Outcome;

pub(super) fn export(
    repo: &dyn Repository,
    summary_id: i64,
    exports_dir: &Path,
) -> Result<Outcome, AppError> {
    let path = summaries::export_markdown(repo, summary_id, exports_dir)?;
    Ok(Outcome::confirmed(
        format!("Exported to {}", path.display()),
        None,
    ))
}
