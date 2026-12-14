// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Conversational assistance for the creation forms (C20).
//!
//! The user describes what they want to record; an ACP agent replies with a
//! structured `pmp-proposal` block that PMP validates with the same rules as
//! the normal forms. Nothing is written here: the form copies the accepted
//! fields into its draft and the user still saves through the usual use case.
//!
//! The agent never receives the write MCP server for these sessions, so it
//! cannot create records behind the user's back.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::db::repository::Repository;
use crate::domain::error::AppError;
use crate::domain::task::Priority;
use crate::domain::task_description::{compose_description, split_description};
use crate::domain::validation::{
    normalize_working_dir, validate_dependency_count, validate_name, validate_text,
};
use crate::domain::version::VersionStatus;

/// Fence language that carries the machine-readable proposal.
pub const PROPOSAL_FENCE: &str = "pmp-proposal";

/// The form that asked for assistance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FormKind {
    Project,
    Version,
    Task,
}

impl FormKind {
    /// Canonical name used in prompts and validation messages.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Version => "version",
            Self::Task => "task",
        }
    }
}

/// The values currently in the form, before asking the agent for help. Plain
/// strings so the draft can travel through the event loop without borrowing
/// text areas.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormDraft {
    pub kind: Option<FormKind>,
    pub project_id: Option<i64>,
    pub version_id: Option<i64>,
    pub task_id: Option<i64>,
    pub name: String,
    pub description: String,
    pub working_dir: String,
    /// Version status (`backlog`, `open`, `released`) or task status.
    pub status: Option<String>,
    pub priority: Option<Priority>,
    pub depends_on_ids: Vec<i64>,
}

impl FormDraft {
    pub fn new(kind: FormKind) -> Self {
        Self {
            kind: Some(kind),
            ..Self::default()
        }
    }

    pub fn kind(&self) -> FormKind {
        self.kind.unwrap_or(FormKind::Project)
    }

    /// Title of the modal, matching the form it assists.
    pub fn title(&self) -> &'static str {
        match (self.kind(), self.project_id, self.version_id, self.task_id) {
            (FormKind::Project, Some(_), _, _) => "Edit project",
            (FormKind::Project, None, _, _) => "New project",
            (FormKind::Version, _, Some(_), _) => "Edit version",
            (FormKind::Version, _, None, _) => "New version",
            (FormKind::Task, _, _, Some(_)) => "Edit task",
            (FormKind::Task, _, _, None) => "New task",
        }
    }
}

/// A structured proposal returned by the agent. Every field is optional: a
/// missing field keeps the form value the user already typed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Proposal {
    Project {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        working_dir: Option<String>,
    },
    Version {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
    },
    Task {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requirements: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        benefits: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        priority: Option<Priority>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        depends_on: Option<Vec<i64>>,
    },
}

impl Proposal {
    pub fn kind(&self) -> FormKind {
        match self {
            Self::Project { .. } => FormKind::Project,
            Self::Version { .. } => FormKind::Version,
            Self::Task { .. } => FormKind::Task,
        }
    }

    pub fn summary(&self) -> Option<&str> {
        match self {
            Self::Project { summary, .. }
            | Self::Version { summary, .. }
            | Self::Task { summary, .. } => summary.as_deref(),
        }
    }

    /// Human-readable changes, compared with the draft that started the
    /// conversation. Fields the agent kept identical are omitted.
    pub fn changes(&self, draft: &FormDraft) -> Vec<Change> {
        let mut changes = Vec::new();
        let mut push = |field: &'static str, before: String, after: String| {
            if before != after {
                changes.push(Change {
                    field,
                    before,
                    after,
                });
            }
        };
        match self {
            Self::Project {
                name,
                description,
                working_dir,
                ..
            } => {
                if let Some(name) = name {
                    push("name", draft.name.clone(), name.clone());
                }
                if let Some(description) = description {
                    push(
                        "description",
                        draft.description.clone(),
                        description.clone(),
                    );
                }
                if let Some(working_dir) = working_dir {
                    push(
                        "working dir",
                        draft.working_dir.clone(),
                        working_dir.clone(),
                    );
                }
            }
            Self::Version {
                name,
                description,
                status,
                ..
            } => {
                if let Some(name) = name {
                    push("name", draft.name.clone(), name.clone());
                }
                if let Some(description) = description {
                    push(
                        "description",
                        draft.description.clone(),
                        description.clone(),
                    );
                }
                if let Some(status) = status {
                    push(
                        "status",
                        draft.status.clone().unwrap_or_default(),
                        status.clone(),
                    );
                }
            }
            Self::Task {
                name,
                context,
                requirements,
                benefits,
                priority,
                depends_on,
                ..
            } => {
                let sections = split_description(&draft.description);
                if let Some(name) = name {
                    push("name", draft.name.clone(), name.clone());
                }
                if let Some(context) = context {
                    push("context", sections.context.clone(), context.clone());
                }
                if let Some(requirements) = requirements {
                    push(
                        "requirements",
                        sections.requirements.clone(),
                        requirements.clone(),
                    );
                }
                if let Some(benefits) = benefits {
                    push("benefits", sections.benefits.clone(), benefits.clone());
                }
                if let Some(priority) = priority {
                    let before = draft.priority.unwrap_or(Priority::Medium);
                    push(
                        "priority",
                        before.label().to_string(),
                        priority.label().to_string(),
                    );
                }
                if let Some(depends_on) = depends_on {
                    push(
                        "dependencies",
                        describe_ids(&draft.depends_on_ids),
                        describe_ids(depends_on),
                    );
                }
            }
        }
        changes
    }
}

fn describe_ids(ids: &[i64]) -> String {
    if ids.is_empty() {
        "none".to_string()
    } else {
        ids.iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// One field the proposal would overwrite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub field: &'static str,
    pub before: String,
    pub after: String,
}

/// What the TUI needs to launch the assistant: the prompt with all context
/// and a directory that exists for the agent process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedAssistant {
    pub prompt: String,
    pub cwd: PathBuf,
}

/// Extracts the last `pmp-proposal` fenced block. `Ok(None)` means the agent
/// answered conversationally (a question, for example); malformed JSON is an
/// error the user can correct with a follow-up.
pub fn parse_proposal(text: &str) -> Result<Option<Proposal>, String> {
    let mut blocks: Vec<String> = Vec::new();
    let mut current: Option<Vec<&str>> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if current.is_none()
            && trimmed.trim_start_matches('`') == PROPOSAL_FENCE.trim_start_matches('`')
        {
            current = Some(Vec::new());
            continue;
        }
        if let Some(lines) = current.as_mut() {
            if trimmed == "```" {
                blocks.push(lines.join("\n"));
                current = None;
            } else {
                lines.push(line);
            }
        }
    }
    let Some(block) = blocks.last() else {
        return Ok(None);
    };
    serde_json::from_str(block)
        .map(Some)
        .map_err(|error| format!("the pmp-proposal block is not valid JSON: {error}"))
}

/// Validates a proposal with the same rules as the normal forms. Nothing is
/// written: a valid proposal only means the form can safely copy its fields.
pub fn validate(
    repo: &dyn Repository,
    draft: &FormDraft,
    proposal: &Proposal,
) -> Result<(), AppError> {
    if proposal.kind() != draft.kind() {
        return Err(AppError::Validation(format!(
            "the agent proposed a {} but this form creates a {}",
            proposal.kind().as_str(),
            draft.kind().as_str()
        )));
    }
    match proposal {
        Proposal::Project {
            name,
            description,
            working_dir,
            ..
        } => {
            if let Some(name) = name {
                validate_name("project", name)?;
            }
            if let Some(description) = description {
                validate_text("project", "description", description)?;
            }
            if let Some(working_dir) = working_dir {
                normalize_working_dir(Some(working_dir))?;
            }
        }
        Proposal::Version {
            name,
            description,
            status,
            ..
        } => {
            if let Some(name) = name {
                validate_name("version", name)?;
            }
            if let Some(description) = description {
                validate_text("version", "description", description)?;
            }
            if let Some(status) = status {
                VersionStatus::try_from(status.as_str())?;
            }
        }
        Proposal::Task {
            name,
            context,
            requirements,
            benefits,
            priority: _,
            depends_on,
            ..
        } => {
            if let Some(name) = name {
                validate_name("task", name)?;
            }
            if let Some(depends_on) = depends_on {
                validate_dependency_count(depends_on.len())?;
                let version_id = draft.version_id.ok_or_else(|| {
                    AppError::Validation("the task form has no version".to_string())
                })?;
                let tasks = repo.list_tasks_by_version(version_id)?;
                for dependency in depends_on {
                    if draft.task_id == Some(*dependency) {
                        return Err(AppError::Validation(
                            "a task cannot depend on itself".to_string(),
                        ));
                    }
                    if !tasks.iter().any(|task| task.id == Some(*dependency)) {
                        return Err(AppError::Validation(format!(
                            "task #{dependency} is not part of this version"
                        )));
                    }
                    if let Some(task_id) = draft.task_id
                        && crate::application::dependencies::would_create_cycle(
                            repo,
                            task_id,
                            *dependency,
                        )?
                    {
                        return Err(AppError::Validation(format!(
                            "depending on task #{dependency} would create a cycle"
                        )));
                    }
                }
            }
            let mut sections = split_description(&draft.description);
            if let Some(context) = context {
                sections.context.clone_from(context);
            }
            if let Some(requirements) = requirements {
                sections.requirements.clone_from(requirements);
            }
            if let Some(benefits) = benefits {
                sections.benefits.clone_from(benefits);
            }
            validate_text(
                "task",
                "description",
                &compose_description(
                    &sections.context,
                    &sections.requirements,
                    &sections.benefits,
                ),
            )?;
        }
    }
    if proposal_is_empty(proposal) {
        return Err(AppError::Validation(
            "the proposal does not change any field".to_string(),
        ));
    }
    Ok(())
}

fn proposal_is_empty(proposal: &Proposal) -> bool {
    match proposal {
        Proposal::Project {
            name,
            description,
            working_dir,
            ..
        } => name.is_none() && description.is_none() && working_dir.is_none(),
        Proposal::Version {
            name,
            description,
            status,
            ..
        } => name.is_none() && description.is_none() && status.is_none(),
        Proposal::Task {
            name,
            context,
            requirements,
            benefits,
            priority,
            depends_on,
            ..
        } => {
            name.is_none()
                && context.is_none()
                && requirements.is_none()
                && benefits.is_none()
                && priority.is_none()
                && depends_on.is_none()
        }
    }
}

/// Builds the first prompt and picks the directory the agent process runs in.
/// The context comes from the repository; the form only supplies what the
/// user typed.
pub fn prepare(
    repo: &dyn Repository,
    draft: &FormDraft,
    fallback_cwd: Option<&Path>,
) -> Result<PreparedAssistant, AppError> {
    let context = context_lines(repo, draft)?;
    let kind = draft.kind();
    let mut prompt = String::new();
    prompt.push_str(
        "You are the form assistant of PMP, a local project manager.\n\
         Help the user describe the record they are creating or editing. You cannot \
         create or modify records: do not use tools, do not ask to run commands and do not \
         modify files. Reply only with advice and, when ready, one machine-readable \
         proposal that PMP will validate and show to the user.\n\n",
    );
    let _ = writeln!(prompt, "Record type: {}", kind.as_str());
    let _ = writeln!(prompt, "Form title: {}", draft.title());
    prompt.push_str("\nCurrent draft (already typed by the user):\n");
    for line in draft_lines(draft) {
        let _ = writeln!(prompt, "- {line}");
    }
    if !context.is_empty() {
        prompt.push_str("\nContext:\n");
        for line in &context {
            let _ = writeln!(prompt, "- {line}");
        }
    }
    prompt.push_str("\nRules:\n");
    for line in rules(draft) {
        let _ = writeln!(prompt, "- {line}");
    }
    prompt.push_str("\nProposal format:\n");
    prompt.push_str(&format!(
        "When you have enough information, end your reply with exactly one fenced \
         block tagged `{PROPOSAL_FENCE}` containing a JSON object:\n\
         ```{PROPOSAL_FENCE}\n{}\n```\n\
         Include only the fields PMP should fill; omitted fields keep the user's \
         current value. Do not put anything after the block. If you need more \
         information, ask one short question and omit the block entirely.\n",
        schema(kind)
    ));
    Ok(PreparedAssistant {
        prompt,
        cwd: choose_cwd(repo, draft, fallback_cwd)?,
    })
}

fn draft_lines(draft: &FormDraft) -> Vec<String> {
    let or_empty = |value: &str| {
        if value.trim().is_empty() {
            "(empty)".to_string()
        } else {
            value.to_string()
        }
    };
    let mut lines = vec![
        format!("name: {}", or_empty(&draft.name)),
        format!("description: {}", or_empty(&draft.description)),
    ];
    if draft.kind() == FormKind::Project {
        lines.push(format!("working dir: {}", or_empty(&draft.working_dir)));
    }
    if let Some(status) = &draft.status {
        lines.push(format!("status: {status}"));
    }
    if let Some(priority) = draft.priority {
        lines.push(format!(
            "priority: {} ({})",
            priority.label(),
            priority as i64
        ));
    }
    if draft.kind() == FormKind::Task {
        let sections = split_description(&draft.description);
        if !sections.context.trim().is_empty() {
            lines.push(format!("context: {}", sections.context));
        }
        if !sections.requirements.trim().is_empty() {
            lines.push(format!("requirements: {}", sections.requirements));
        }
        if !sections.benefits.trim().is_empty() {
            lines.push(format!("benefits: {}", sections.benefits));
        }
        lines.push(format!(
            "dependencies: {}",
            describe_ids(&draft.depends_on_ids)
        ));
    }
    lines
}

fn context_lines(repo: &dyn Repository, draft: &FormDraft) -> Result<Vec<String>, AppError> {
    let mut lines = Vec::new();
    match draft.kind() {
        FormKind::Project => {
            let projects = repo.list_projects()?;
            if !projects.is_empty() {
                lines.push(format!(
                    "existing projects: {}",
                    projects
                        .iter()
                        .map(|project| project.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            lines.push(
                "constraints: name is required (max 200 bytes); working dir, when set, \
                 must be an absolute path"
                    .to_string(),
            );
        }
        FormKind::Version => {
            let project_id = draft.project_id.ok_or_else(|| {
                AppError::Validation("the version form has no project".to_string())
            })?;
            let project = repo.get_project(project_id)?;
            lines.push(format!("project: {} (#{project_id})", project.name));
            if !project.description.trim().is_empty() {
                lines.push(format!("project description: {}", project.description));
            }
            let versions = repo.list_versions_by_project(project_id)?;
            if !versions.is_empty() {
                lines.push(format!(
                    "existing versions: {}",
                    versions
                        .iter()
                        .map(|version| format!("{} ({})", version.name, version.status.as_str()))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            lines.push(format!(
                "constraints: name is required (max 200 bytes); status must be one of {}",
                VersionStatus::all()
                    .iter()
                    .map(|status| status.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        FormKind::Task => {
            let version_id = draft
                .version_id
                .ok_or_else(|| AppError::Validation("the task form has no version".to_string()))?;
            let version = repo.get_version(version_id)?;
            let project = repo.get_project(version.project_id)?;
            lines.push(format!(
                "project: {} (#{})",
                project.name, version.project_id
            ));
            lines.push(format!(
                "version: {} (#{version_id}, {})",
                version.name,
                version.status.as_str()
            ));
            if !version.description.trim().is_empty() {
                lines.push(format!("version description: {}", version.description));
            }
            let tasks = repo.list_tasks_by_version(version_id)?;
            if !tasks.is_empty() {
                lines.push("tasks in this version (id, name, status, priority):".to_string());
                for task in &tasks {
                    if task.id == draft.task_id {
                        continue;
                    }
                    let id = task.id.unwrap_or_default();
                    lines.push(format!(
                        "  #{id} {} [{}] priority {}",
                        task.name,
                        task.status.as_str(),
                        task.priority as i64
                    ));
                }
            }
            if let Some(task_id) = draft.task_id {
                lines.push(format!("editing task #{task_id}"));
            }
            lines.push(
                "constraints: name is required; priority is 1 (low), 2 (medium) or \
                 3 (high); depends_on is the complete list of task ids this task waits \
                 for and every id must appear in the list above"
                    .to_string(),
            );
        }
    }
    Ok(lines)
}

fn rules(draft: &FormDraft) -> Vec<String> {
    let mut rules = vec![
        "Ask only for information that is missing or ambiguous; keep the user's \
         wording when it already works."
            .to_string(),
        "Write descriptions in the same language as the user.".to_string(),
    ];
    match draft.kind() {
        FormKind::Project => rules.push(
            "For a new project propose name, description and, only when the user gave \
             it, working dir."
                .to_string(),
        ),
        FormKind::Version => rules.push(
            "For a version propose name (semver when possible), description and status."
                .to_string(),
        ),
        FormKind::Task => rules.push(
            "For a task use the sections context, requirements and benefits instead of \
             a single description; propose priority and the dependency ids."
                .to_string(),
        ),
    }
    rules
}

fn schema(kind: FormKind) -> &'static str {
    match kind {
        FormKind::Project => {
            r#"{"kind":"project","summary":"why these values","name":"...","description":"...","working_dir":"/absolute/path"}"#
        }
        FormKind::Version => {
            r#"{"kind":"version","summary":"why these values","name":"1.2.0","description":"...","status":"backlog|open|released"}"#
        }
        FormKind::Task => {
            r#"{"kind":"task","summary":"why these values","name":"...","context":"...","requirements":"...","benefits":"...","priority":2,"depends_on":[1,2]}"#
        }
    }
}

fn choose_cwd(
    repo: &dyn Repository,
    draft: &FormDraft,
    fallback: Option<&Path>,
) -> Result<PathBuf, AppError> {
    let from_project = || -> Result<Option<String>, AppError> {
        let project_id = match draft.kind() {
            FormKind::Project => draft.project_id,
            FormKind::Version => draft.project_id,
            FormKind::Task => match draft.version_id {
                Some(version_id) => Some(repo.get_version(version_id)?.project_id),
                None => None,
            },
        };
        match project_id {
            Some(project_id) => Ok(repo.get_project(project_id)?.working_dir),
            None => Ok(None),
        }
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if draft.kind() == FormKind::Project && !draft.working_dir.trim().is_empty() {
        candidates.push(PathBuf::from(draft.working_dir.trim()));
    }
    if let Some(working_dir) = from_project()?
        && !working_dir.trim().is_empty()
    {
        candidates.push(PathBuf::from(working_dir));
    }
    if let Some(fallback) = fallback {
        candidates.push(fallback.to_path_buf());
    }
    candidates
        .into_iter()
        .find(|path| path.is_dir())
        .ok_or_else(|| {
            AppError::Validation(
                "agent assistance needs an existing working directory; set one on the \
                 project or start pmp from a directory"
                    .to_string(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::repository::{ProjectRepository, VersionRepository};
    use crate::db::stub::StubRepository;

    fn repo() -> (StubRepository, i64, i64) {
        let repo = StubRepository::default();
        let project = repo.create_project("Alpha", "Main project", None).unwrap();
        let version = repo
            .create_version(project.id.unwrap(), "v1.0.0", "")
            .unwrap();
        (repo, project.id.unwrap(), version.id.unwrap())
    }

    fn task_draft(version_id: i64) -> FormDraft {
        FormDraft {
            kind: Some(FormKind::Task),
            version_id: Some(version_id),
            priority: Some(Priority::Medium),
            ..FormDraft::default()
        }
    }

    #[test]
    fn parses_the_last_proposal_block() {
        let text = "First:\n```pmp-proposal\n{\"kind\":\"project\",\"name\":\"Old\"}\n```\n\
                    Better:\n```pmp-proposal\n{\"kind\":\"project\",\"name\":\"New\",\"summary\":\"ok\"}\n```\n";
        let proposal = parse_proposal(text).unwrap().unwrap();
        assert_eq!(proposal.kind(), FormKind::Project);
        match proposal {
            Proposal::Project { name, summary, .. } => {
                assert_eq!(name.as_deref(), Some("New"));
                assert_eq!(summary.as_deref(), Some("ok"));
            }
            other => panic!("unexpected proposal: {other:?}"),
        }
    }

    #[test]
    fn conversational_replies_have_no_proposal() {
        assert_eq!(
            parse_proposal("Which version should this go into?").unwrap(),
            None
        );
    }

    #[test]
    fn malformed_proposals_are_reported_without_panicking() {
        let error = parse_proposal("```pmp-proposal\n{not json}\n```").unwrap_err();
        assert!(error.contains("not valid JSON"), "{error}");
    }

    #[test]
    fn proposal_changes_skip_unchanged_fields() {
        let draft = FormDraft {
            kind: Some(FormKind::Project),
            name: "Alpha".to_string(),
            ..FormDraft::default()
        };
        let proposal = Proposal::Project {
            summary: None,
            name: Some("Alpha".to_string()),
            description: Some("Better".to_string()),
            working_dir: None,
        };
        let changes = proposal.changes(&draft);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].field, "description");
        assert_eq!(changes[0].after, "Better");
    }

    #[test]
    fn task_sections_are_merged_with_the_current_description() {
        let (repo, _, version_id) = repo();
        let draft = FormDraft {
            description: "## Context\n\nOld context\n\n## Benefits\n\nOld benefit".to_string(),
            ..task_draft(version_id)
        };
        let proposal = Proposal::Task {
            summary: None,
            name: None,
            context: Some("New context".to_string()),
            requirements: Some("- one".to_string()),
            benefits: None,
            priority: None,
            depends_on: None,
        };
        validate(&repo, &draft, &proposal).unwrap();
        let changes = proposal.changes(&draft);
        assert_eq!(changes.len(), 2);
        assert_eq!(changes[0].field, "context");
        assert_eq!(changes[1].field, "requirements");
    }

    #[test]
    fn rejects_a_proposal_for_another_form() {
        let (repo, _, version_id) = repo();
        let proposal = Proposal::Project {
            summary: None,
            name: Some("Alpha".to_string()),
            description: None,
            working_dir: None,
        };
        let error = validate(&repo, &task_draft(version_id), &proposal).unwrap_err();
        assert!(
            error.user_message().contains("proposed a project"),
            "{error}"
        );
    }

    #[test]
    fn rejects_unknown_dependencies() {
        let (repo, _, version_id) = repo();
        let proposal = Proposal::Task {
            summary: None,
            name: None,
            context: Some("Context".to_string()),
            requirements: None,
            benefits: None,
            priority: None,
            depends_on: Some(vec![99]),
        };
        let error = validate(&repo, &task_draft(version_id), &proposal).unwrap_err();
        assert!(error.user_message().contains("#99"), "{error}");
    }

    #[test]
    fn rejects_an_empty_proposal() {
        let (repo, _, version_id) = repo();
        let proposal = Proposal::Task {
            summary: Some("nothing".to_string()),
            name: None,
            context: None,
            requirements: None,
            benefits: None,
            priority: None,
            depends_on: None,
        };
        let error = validate(&repo, &task_draft(version_id), &proposal).unwrap_err();
        assert!(error.user_message().contains("does not change"), "{error}");
    }

    #[test]
    fn prompt_has_the_draft_context_and_schema() {
        let (repo, _, version_id) = repo();
        let draft = FormDraft {
            name: "Draft".to_string(),
            ..task_draft(version_id)
        };
        let dir = tempfile::tempdir().unwrap();
        let prepared = prepare(&repo, &draft, Some(dir.path())).unwrap();
        assert!(prepared.prompt.contains("Record type: task"));
        assert!(prepared.prompt.contains("name: Draft"));
        assert!(prepared.prompt.contains("version: v1.0.0"));
        assert!(prepared.prompt.contains("pmp-proposal"));
        assert!(prepared.prompt.contains("depends_on"));
    }
}
