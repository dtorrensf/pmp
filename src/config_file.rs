// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Safe, reusable edits of `config.toml`.
//!
//! `pmp config set` edits one key per invocation; the agents assistant needs to
//! create or update a whole `[agents.<name>]` profile in a single write. Both
//! go through this module so there is one implementation of the guarantees that
//! matter:
//!
//! - Edits are rendered with [`toml_edit`], so comments, key order and the
//!   formatting of everything the command does not touch survive.
//! - The file is replaced atomically (temporary file in the same directory plus
//!   `rename`) and keeps the permissions it already had.
//! - A symlinked `config.toml` (dotfiles setups) is followed, keeping the link.
//! - Missing directories and files are created.
//! - Malformed TOML, and a non-table `agents` or `agents.<name>`, are rejected
//!   without writing anything.
//! - Only `command` and `args` are ever written. `env` is neither modified nor
//!   exposed by the API: it can hold credentials and belongs to the user's
//!   editor.
//!
//! An edit is first planned ([`plan_agent_profile`]) and then committed
//! ([`Plan::commit`]). Planning renders the resulting document without touching
//! disk, which is what `--dry-run` needs, and commits are skipped when the
//! profile already matches (idempotency).

use std::path::{Path, PathBuf};

use toml_edit::{Array, DocumentMut, Item, Table, value};

/// Agent profile names are also TOML keys and `[agents.<name>]` headers, so keep
/// them to a conservative alphabet.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

/// A complete agent profile as written by this module: only `command` and
/// `args`, never `env`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    name: String,
    command: String,
    args: Vec<String>,
}

impl Profile {
    /// Validates and normalizes a profile. The command is trimmed and must not
    /// be empty; the name must satisfy [`is_valid_name`].
    pub fn new(
        name: impl Into<String>,
        command: impl Into<String>,
        args: Vec<String>,
    ) -> Result<Self, String> {
        let name = name.into();
        if !is_valid_name(&name) {
            return Err(format!(
                "agent profile name '{name}' is not valid; use letters, digits, '-' and '_'"
            ));
        }
        let command = command.into();
        let command = validate_command(&command)?.to_string();
        Ok(Self {
            name,
            command,
            args,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn args(&self) -> &[String] {
        &self.args
    }
}

/// Validates the `command` of a profile, returning it trimmed.
pub fn validate_command(command: &str) -> Result<&str, String> {
    let command = command.trim();
    if command.is_empty() {
        return Err("agent command cannot be empty".to_string());
    }
    Ok(command)
}

/// Parses the `args` value the way `pmp config set agents.<name>.args` accepts
/// it: a TOML array of strings.
pub fn parse_args(raw: &str) -> Result<Vec<String>, String> {
    let parsed: toml::Value = toml::from_str(&format!("args = {raw}")).map_err(|error| {
        format!("args must be a TOML array of strings, e.g. '[\"--stdio\"]': {error}")
    })?;
    let args: Vec<String> = parsed
        .get("args")
        .and_then(toml::Value::as_array)
        .ok_or_else(|| "args must be a TOML array of strings".to_string())?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| "every arg must be a string".to_string())
        })
        .collect::<Result<_, _>>()?;
    Ok(args)
}

/// What to do when the profile already exists with a different command or args.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    /// Leave the profile untouched and report it as skipped.
    Preserve,
    /// Overwrite only `command` and `args`, keeping `env` and everything else.
    Replace,
    /// Refuse the edit with a conflict error; the caller decides what to ask.
    Reject,
}

/// Result of planning or committing a profile edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// The profile did not exist and is created.
    Created,
    /// The profile existed with other values and is rewritten.
    Updated,
    /// The profile already had exactly these values; nothing is written.
    Unchanged,
    /// The profile existed with other values and [`Existing::Preserve`] kept it.
    Skipped,
}

impl Change {
    pub fn is_write(self) -> bool {
        matches!(self, Self::Created | Self::Updated)
    }
}

/// A rendered edit waiting to be committed.
///
/// The resulting document text is intentionally private: it contains the whole
/// file, including any `env` secrets, and callers only need the change, the
/// target path, the profile they asked for and a safe preview of the section.
pub struct Plan {
    path: PathBuf,
    target: PathBuf,
    text: String,
    profile: Profile,
    change: Change,
}

impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan")
            .field("path", &self.path)
            .field("target", &self.target)
            .field("profile", &self.profile)
            .field("change", &self.change)
            .finish_non_exhaustive()
    }
}

impl Plan {
    pub fn change(&self) -> Change {
        self.change
    }

    /// The `config.toml` path as given to [`plan_agent_profile`].
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The file that will actually be replaced (the symlink target, if any).
    pub fn target(&self) -> &Path {
        &self.target
    }

    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    /// The `[agents.<name>]` section that the edit would leave on disk, without
    /// any other section and therefore without credentials.
    pub fn preview(&self) -> String {
        let mut document = DocumentMut::new();
        let table = child(&mut document, &["agents", self.profile.name()])
            .expect("a fresh document always accepts an agent profile");
        write_profile(table, &self.profile);
        document.to_string()
    }

    /// Writes the plan unless it is a no-op, and returns what happened. The
    /// returned change is the planned one: `Created`, `Updated`, `Unchanged` or
    /// `Skipped`.
    pub fn commit(self) -> Result<Change, String> {
        if self.change.is_write() {
            write_config(&self.target, &self.text)?;
        }
        Ok(self.change)
    }
}

/// Renders the edit for `profile` without writing it.
pub fn plan_agent_profile(
    config_file: &Path,
    profile: Profile,
    existing: Existing,
) -> Result<Plan, String> {
    let mut document = load_document(config_file)?;
    let change = match existing_profile(&document, profile.name())? {
        None => Change::Created,
        Some(table) if profile_matches(table, &profile) => Change::Unchanged,
        Some(_) => match existing {
            Existing::Preserve => Change::Skipped,
            Existing::Reject => {
                return Err(format!(
                    "agent profile '{}' already exists with a different command or args; \
                     confirm the change to overwrite it or edit {} manually",
                    profile.name(),
                    config_file.display()
                ));
            }
            Existing::Replace => Change::Updated,
        },
    };
    if change.is_write() {
        let table = child(&mut document, &["agents", profile.name()])?;
        write_profile(table, &profile);
    }
    Ok(Plan {
        path: config_file.to_path_buf(),
        target: resolve_target(config_file),
        text: document.to_string(),
        profile,
        change,
    })
}

/// Plans and commits an edit in one call.
pub fn upsert_agent_profile(
    config_file: &Path,
    profile: Profile,
    existing: Existing,
) -> Result<Change, String> {
    plan_agent_profile(config_file, profile, existing)?.commit()
}

fn existing_profile<'a>(
    document: &'a DocumentMut,
    name: &str,
) -> Result<Option<&'a Table>, String> {
    let Some(item) = document.as_table().get("agents") else {
        return Ok(None);
    };
    let Item::Table(agents) = item else {
        return Err("'agents' is not a regular table in config.toml; edit it manually".to_string());
    };
    match agents.get(name) {
        None => Ok(None),
        Some(Item::Table(profile)) => Ok(Some(profile)),
        Some(_) => Err(format!(
            "'agents.{name}' is not a regular table in config.toml; edit it manually"
        )),
    }
}

/// Whether the profile table already holds exactly this command and these args.
/// A missing `args` means an empty list; an `args` that is not an array of
/// strings never matches.
fn profile_matches(table: &Table, profile: &Profile) -> bool {
    table.get("command").and_then(Item::as_str) == Some(profile.command())
        && profile_args(table).as_deref() == Some(profile.args())
}

/// The args of a profile table, or `None` when the key is not an array of
/// strings (so it never counts as already matching).
fn profile_args(table: &Table) -> Option<Vec<String>> {
    match table.get("args") {
        None => Some(Vec::new()),
        Some(item) => item
            .as_array()?
            .iter()
            .map(|value| value.as_str().map(str::to_string))
            .collect(),
    }
}

fn write_profile(table: &mut Table, profile: &Profile) {
    table.insert("command", value(profile.command()));
    if profile.args().is_empty() {
        // An absent `args` is an empty list; dropping the key keeps creating a
        // profile with no arguments as `[agents.x]\ncommand = "..."`.
        table.remove("args");
        return;
    }
    let mut array = Array::new();
    for arg in profile.args() {
        array.push(arg.as_str());
    }
    table.insert("args", value(array));
}

/// Reads `config.toml`, rejecting malformed TOML before anything is edited.
pub(crate) fn load_document(config_file: &Path) -> Result<DocumentMut, String> {
    match read_optional(config_file)? {
        Some(text) => text.parse::<DocumentMut>().map_err(|error| {
            format!(
                "{} is not valid TOML ({error}); fix it before editing it with pmp",
                config_file.display()
            )
        }),
        None => Ok(DocumentMut::new()),
    }
}

pub(crate) fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {}: {error}", path.display())),
    }
}

/// Navigates to (and creates) the table at `path`, refusing to turn an inline
/// table or a scalar into a table behind the user's back.
///
/// Intermediate tables are created implicit, so setting `agents.claude.command`
/// writes `[agents.claude]` without an empty `[agents]` header.
pub(crate) fn child<'a>(
    document: &'a mut DocumentMut,
    path: &[&str],
) -> Result<&'a mut Table, String> {
    let mut table = document.as_table_mut();
    for (index, key) in path.iter().enumerate() {
        if !table.contains_key(key) {
            let mut created = Table::new();
            created.set_implicit(index + 1 < path.len());
            table.insert(key, Item::Table(created));
        }
        let item = table
            .get_mut(key)
            .ok_or_else(|| format!("cannot access '{key}' in config.toml"))?;
        table = match item {
            Item::Table(table) => table,
            _ => {
                return Err(format!(
                    "'{key}' is not a regular table in config.toml; edit it manually"
                ));
            }
        };
    }
    table.set_implicit(false);
    Ok(table)
}

/// Replaces `config_file` atomically, following symlinks and keeping mode.
pub(crate) fn write_config(config_file: &Path, text: &str) -> Result<(), String> {
    // Follow a symlinked config (dotfiles setups) instead of replacing the
    // link with a regular file.
    let target = resolve_target(config_file);
    let parent = target
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", target.display()))?;
    std::fs::create_dir_all(parent)
        .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    // Replacing the file must not widen its permissions: it can contain agent
    // credentials, so keep whatever mode the user already had (0600, 0640...).
    let permissions = std::fs::metadata(&target)
        .ok()
        .map(|metadata| metadata.permissions());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temporary = target.with_extension(format!("toml.tmp-{}-{stamp}", std::process::id()));
    std::fs::write(&temporary, text)
        .map_err(|error| format!("cannot write {}: {error}", temporary.display()))?;
    if let Some(permissions) = permissions {
        let _ = std::fs::set_permissions(&temporary, permissions);
    }
    std::fs::rename(&temporary, &target).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        format!("cannot replace {}: {error}", target.display())
    })
}

/// Resolves a chain of symlinks without requiring the final target to exist,
/// so a dangling or to-be-created config still writes through the link.
fn resolve_target(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    // Cycles are not a supported setup; a small bound keeps the loop finite.
    for _ in 0..8 {
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let Ok(link) = std::fs::read_link(&current) else {
                    break;
                };
                current = if link.is_absolute() {
                    link
                } else {
                    current
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(link)
                };
            }
            _ => break,
        }
    }
    current
}

#[cfg(test)]
mod tests;
