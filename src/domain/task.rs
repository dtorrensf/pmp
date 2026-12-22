// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
use serde::de;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::domain::error::AppError;
use crate::domain::validation;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Todo,
    InProgress,
    InReview,
    Done,
}

impl Status {
    pub fn as_str(&self) -> &'static str {
        match self {
            Status::Todo => "todo",
            Status::InProgress => "in_progress",
            Status::InReview => "in_review",
            Status::Done => "done",
        }
    }

    pub fn next(self) -> Status {
        match self {
            Status::Todo => Status::InProgress,
            Status::InProgress => Status::InReview,
            Status::InReview => Status::Done,
            Status::Done => Status::Todo,
        }
    }

    pub fn previous(self) -> Status {
        match self {
            Status::Todo => Status::Done,
            Status::InProgress => Status::Todo,
            Status::InReview => Status::InProgress,
            Status::Done => Status::InReview,
        }
    }

    pub fn cycle_next(self) -> Option<Status> {
        match self {
            Status::Todo => Some(Status::InProgress),
            Status::InProgress => Some(Status::InReview),
            Status::InReview => Some(Status::Done),
            Status::Done => None,
        }
    }

    pub fn cycle_previous(self) -> Option<Status> {
        match self {
            Status::Todo => None,
            Status::InProgress => Some(Status::Todo),
            Status::InReview => Some(Status::InProgress),
            Status::Done => Some(Status::InReview),
        }
    }

    pub fn all() -> [Status; 4] {
        [
            Status::Todo,
            Status::InProgress,
            Status::InReview,
            Status::Done,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            Status::Todo => "Todo",
            Status::InProgress => "In Progress",
            Status::InReview => "In Review",
            Status::Done => "Done",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub enum Priority {
    Low = 1,
    Medium = 2,
    High = 3,
}

impl Priority {
    pub fn next(self) -> Priority {
        match self {
            Priority::Low => Priority::Medium,
            Priority::Medium => Priority::High,
            Priority::High => Priority::Low,
        }
    }

    pub fn previous(self) -> Priority {
        match self {
            Priority::Low => Priority::High,
            Priority::Medium => Priority::Low,
            Priority::High => Priority::Medium,
        }
    }

    pub fn cycle_next(self) -> Option<Priority> {
        match self {
            Priority::Low => Some(Priority::Medium),
            Priority::Medium => Some(Priority::High),
            Priority::High => None,
        }
    }

    pub fn cycle_previous(self) -> Option<Priority> {
        match self {
            Priority::Low => None,
            Priority::Medium => Some(Priority::Low),
            Priority::High => Some(Priority::Medium),
        }
    }

    pub fn all() -> [Priority; 3] {
        [Priority::Low, Priority::Medium, Priority::High]
    }

    pub fn label(&self) -> &'static str {
        match self {
            Priority::Low => "Low",
            Priority::Medium => "Medium",
            Priority::High => "High",
        }
    }
}

impl From<Status> for &'static str {
    fn from(status: Status) -> Self {
        status.as_str()
    }
}

impl TryFrom<&str> for Status {
    type Error = AppError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "todo" => Ok(Status::Todo),
            "in_progress" => Ok(Status::InProgress),
            "in_review" => Ok(Status::InReview),
            "done" => Ok(Status::Done),
            _ => Err(AppError::Validation(format!("invalid status: {value}"))),
        }
    }
}

impl From<Priority> for i64 {
    fn from(priority: Priority) -> Self {
        priority as i64
    }
}

impl TryFrom<i64> for Priority {
    type Error = AppError;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Priority::Low),
            2 => Ok(Priority::Medium),
            3 => Ok(Priority::High),
            _ => Err(AppError::Validation(format!("invalid priority: {value}"))),
        }
    }
}

impl Serialize for Priority {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_i64((*self).into())
    }
}

impl<'de> Deserialize<'de> for Priority {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = i64::deserialize(deserializer)?;
        Priority::try_from(value).map_err(de::Error::custom)
    }
}

impl schemars::JsonSchema for Priority {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Priority".into()
    }

    /// The wire format is an integer (`1..=3`), not the Rust variant name.
    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "integer",
            "enum": [1, 2, 3],
            "minimum": 1,
            "maximum": 3,
            "description": "Priority: 1 = Low, 2 = Medium, 3 = High."
        })
    }

    fn inline_schema() -> bool {
        true
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Task {
    pub id: Option<i64>,
    pub project_id: i64,
    pub version_id: i64,
    pub name: String,
    pub description: String,
    pub status: Status,
    pub priority: Priority,
    pub created_at: String,
    pub completed_at: Option<String>,
}

/// Task counts by status.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct TaskCounts {
    pub todo: u32,
    pub in_progress: u32,
    pub in_review: u32,
    pub done: u32,
}

impl TaskCounts {
    /// Counts every task in `tasks` by its status.
    pub fn of(tasks: &[Task]) -> Self {
        let mut counts = Self::default();
        for task in tasks {
            counts.add(task.status);
        }
        counts
    }

    /// Counts every task yielded by `tasks` by its status.
    pub fn from_tasks<'a>(tasks: impl IntoIterator<Item = &'a Task>) -> Self {
        let mut counts = Self::default();
        for task in tasks {
            counts.add(task.status);
        }
        counts
    }

    /// Adds one task with `status` to these counts.
    pub fn add(&mut self, status: Status) {
        match status {
            Status::Todo => self.todo += 1,
            Status::InProgress => self.in_progress += 1,
            Status::InReview => self.in_review += 1,
            Status::Done => self.done += 1,
        }
    }

    /// Number of tasks with `status`.
    pub fn count(&self, status: Status) -> u32 {
        match status {
            Status::Todo => self.todo,
            Status::InProgress => self.in_progress,
            Status::InReview => self.in_review,
            Status::Done => self.done,
        }
    }

    /// Every task, whatever its status.
    pub fn total(&self) -> u32 {
        self.todo + self.in_progress + self.in_review + self.done
    }

    /// Tasks not yet done: the work still in flight.
    pub fn active(&self) -> u32 {
        self.todo + self.in_progress + self.in_review
    }
}

impl From<&[Task]> for TaskCounts {
    fn from(tasks: &[Task]) -> Self {
        Self::of(tasks)
    }
}

/// Tasks per priority.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct PriorityCounts {
    pub low: u32,
    pub medium: u32,
    pub high: u32,
}

impl PriorityCounts {
    /// Counts every task in `tasks` by its priority.
    pub fn of(tasks: &[Task]) -> Self {
        let mut counts = Self::default();
        for task in tasks {
            counts.add(task.priority);
        }
        counts
    }

    /// Adds one task with `priority` to these counts.
    pub fn add(&mut self, priority: Priority) {
        match priority {
            Priority::Low => self.low += 1,
            Priority::Medium => self.medium += 1,
            Priority::High => self.high += 1,
        }
    }

    /// Number of tasks with `priority`.
    pub fn count(&self, priority: Priority) -> u32 {
        match priority {
            Priority::Low => self.low,
            Priority::Medium => self.medium,
            Priority::High => self.high,
        }
    }

    /// Every task, whatever its priority.
    pub fn total(&self) -> u32 {
        self.low + self.medium + self.high
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TaskDependency {
    pub task_id: i64,
    pub depends_on_id: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TaskNote {
    pub id: Option<i64>,
    pub task_id: i64,
    pub content: String,
    pub created_at: String,
}

impl TaskNote {
    /// Creates a not-yet-persisted note, enforcing the content invariant.
    ///
    /// This is the single source of truth for note validation: every
    /// `Repository` implementation uses it so that empty or
    /// whitespace-only content is rejected uniformly with
    /// `AppError::Validation`. `id` and `created_at` are assigned by the
    /// repository on persistence.
    pub fn new(task_id: i64, content: &str) -> Result<TaskNote, AppError> {
        if content.trim().is_empty() {
            return Err(AppError::Validation(
                "note content cannot be empty".to_string(),
            ));
        }
        validation::validate_text("note", "content", content)?;
        Ok(TaskNote {
            id: None,
            task_id,
            content: content.to_string(),
            created_at: String::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use schemars::JsonSchema;

    #[test]
    fn status_serializes_to_snake_case_strings() {
        assert_eq!(serde_json::to_string(&Status::Todo).unwrap(), "\"todo\"");
        assert_eq!(
            serde_json::to_string(&Status::InProgress).unwrap(),
            "\"in_progress\""
        );
        assert_eq!(
            serde_json::to_string(&Status::InReview).unwrap(),
            "\"in_review\""
        );
        assert_eq!(serde_json::to_string(&Status::Done).unwrap(), "\"done\"");
    }

    #[test]
    fn status_round_trips_all_variants() {
        for status in Status::all() {
            let json = serde_json::to_string(&status).unwrap();
            let parsed: Status = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, status);
        }
    }

    #[test]
    fn priority_serializes_to_integers() {
        assert_eq!(serde_json::to_string(&Priority::Low).unwrap(), "1");
        assert_eq!(serde_json::to_string(&Priority::Medium).unwrap(), "2");
        assert_eq!(serde_json::to_string(&Priority::High).unwrap(), "3");
    }

    #[test]
    fn priority_round_trips_all_variants() {
        for priority in [Priority::Low, Priority::Medium, Priority::High] {
            let json = serde_json::to_string(&priority).unwrap();
            let parsed: Priority = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, priority);
        }
    }

    #[test]
    fn priority_try_from_rejects_invalid_values() {
        assert!(Priority::try_from(0).is_err());
        assert!(Priority::try_from(4).is_err());
        assert!(Priority::try_from(-1).is_err());
    }

    #[test]
    fn priority_from_yields_integers() {
        assert_eq!(i64::from(Priority::Low), 1);
        assert_eq!(i64::from(Priority::Medium), 2);
        assert_eq!(i64::from(Priority::High), 3);
    }

    #[test]
    fn task_fields_match_spec() {
        let task = Task {
            id: None,
            project_id: 1,
            version_id: 2,
            name: "Task A".to_string(),
            description: "".to_string(),
            status: Status::Todo,
            priority: Priority::Medium,
            created_at: "now".to_string(),
            completed_at: None,
        };
        assert!(task.id.is_none());
        assert_eq!(task.project_id, 1);
        assert_eq!(task.version_id, 2);
        assert_eq!(task.name, "Task A");
        assert_eq!(task.status, Status::Todo);
        assert_eq!(task.priority, Priority::Medium);
    }

    #[test]
    fn status_cycles_to_next_status() {
        assert_eq!(Status::Todo.next(), Status::InProgress);
        assert_eq!(Status::InProgress.next(), Status::InReview);
        assert_eq!(Status::InReview.next(), Status::Done);
        assert_eq!(Status::Done.next(), Status::Todo);
    }

    #[test]
    fn status_cycles_to_previous_status() {
        assert_eq!(Status::Todo.previous(), Status::Done);
        assert_eq!(Status::InProgress.previous(), Status::Todo);
        assert_eq!(Status::InReview.previous(), Status::InProgress);
        assert_eq!(Status::Done.previous(), Status::InReview);
    }

    #[test]
    fn status_all_contains_all_variants() {
        assert_eq!(Status::all().len(), 4);
        assert!(Status::all().contains(&Status::Todo));
        assert!(Status::all().contains(&Status::InProgress));
        assert!(Status::all().contains(&Status::InReview));
        assert!(Status::all().contains(&Status::Done));
    }

    #[test]
    fn priority_cycles_to_next_priority() {
        assert_eq!(Priority::Low.next(), Priority::Medium);
        assert_eq!(Priority::Medium.next(), Priority::High);
        assert_eq!(Priority::High.next(), Priority::Low);
    }

    #[test]
    fn priority_cycles_to_previous_priority() {
        assert_eq!(Priority::Low.previous(), Priority::High);
        assert_eq!(Priority::Medium.previous(), Priority::Low);
        assert_eq!(Priority::High.previous(), Priority::Medium);
    }

    #[test]
    fn priority_all_contains_all_variants() {
        assert_eq!(Priority::all().len(), 3);
        assert!(Priority::all().contains(&Priority::Low));
        assert!(Priority::all().contains(&Priority::Medium));
        assert!(Priority::all().contains(&Priority::High));
    }

    #[test]
    fn task_dependency_fields_match_spec() {
        let dep = TaskDependency {
            task_id: 7,
            depends_on_id: 3,
        };
        assert_eq!(dep.task_id, 7);
        assert_eq!(dep.depends_on_id, 3);
    }

    #[test]
    fn task_note_fields_match_spec() {
        let note = TaskNote {
            id: Some(5),
            task_id: 7,
            content: "A note".to_string(),
            created_at: "2026-08-21T00:00:00Z".to_string(),
        };
        assert_eq!(note.id, Some(5));
        assert_eq!(note.task_id, 7);
        assert_eq!(note.content, "A note");
        assert_eq!(note.created_at, "2026-08-21T00:00:00Z");
    }

    #[test]
    fn task_note_serializes_and_deserializes() {
        let note = TaskNote {
            id: None,
            task_id: 2,
            content: "note content".to_string(),
            created_at: "now".to_string(),
        };
        let json = serde_json::to_string(&note).unwrap();
        let parsed: TaskNote = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, note);
    }

    #[test]
    fn task_note_clones_and_compares() {
        let note = TaskNote {
            id: Some(1),
            task_id: 2,
            content: "x".to_string(),
            created_at: "t".to_string(),
        };
        let clone = note.clone();
        assert_eq!(note, clone);
    }

    #[test]
    fn task_note_new_rejects_empty_content() {
        assert!(matches!(TaskNote::new(1, ""), Err(AppError::Validation(_))));
    }

    #[test]
    fn task_note_new_rejects_whitespace_only_content() {
        assert!(matches!(
            TaskNote::new(1, "  \t\n  "),
            Err(AppError::Validation(_))
        ));
    }

    #[test]
    fn task_note_new_accepts_valid_content() {
        let note = TaskNote::new(7, "a note").unwrap();
        assert_eq!(note.id, None);
        assert_eq!(note.task_id, 7);
        assert_eq!(note.content, "a note");
        assert_eq!(note.created_at, "");
    }

    #[test]
    fn status_and_priority_impl_json_schema() {
        assert_eq!(Status::schema_name(), "Status");
        assert_eq!(Priority::schema_name(), "Priority");
    }

    #[test]
    fn status_label_returns_human_readable_name() {
        assert_eq!(Status::Todo.label(), "Todo");
        assert_eq!(Status::InProgress.label(), "In Progress");
        assert_eq!(Status::InReview.label(), "In Review");
        assert_eq!(Status::Done.label(), "Done");
    }

    #[test]
    fn priority_label_returns_human_readable_name() {
        assert_eq!(Priority::Low.label(), "Low");
        assert_eq!(Priority::Medium.label(), "Medium");
        assert_eq!(Priority::High.label(), "High");
    }

    #[test]
    fn task_counts_count_each_status_and_totals() {
        let tasks = [
            Task {
                id: Some(1),
                project_id: 1,
                version_id: 1,
                name: "A".into(),
                description: String::new(),
                status: Status::Todo,
                priority: Priority::High,
                created_at: String::new(),
                completed_at: None,
            },
            Task {
                id: Some(2),
                project_id: 1,
                version_id: 1,
                name: "B".into(),
                description: String::new(),
                status: Status::InProgress,
                priority: Priority::Medium,
                created_at: String::new(),
                completed_at: None,
            },
            Task {
                id: Some(3),
                project_id: 1,
                version_id: 1,
                name: "C".into(),
                description: String::new(),
                status: Status::InReview,
                priority: Priority::Low,
                created_at: String::new(),
                completed_at: None,
            },
            Task {
                id: Some(4),
                project_id: 1,
                version_id: 1,
                name: "D".into(),
                description: String::new(),
                status: Status::Done,
                priority: Priority::High,
                created_at: String::new(),
                completed_at: None,
            },
        ];
        let counts = TaskCounts::of(&tasks);
        assert_eq!(
            counts,
            TaskCounts {
                todo: 1,
                in_progress: 1,
                in_review: 1,
                done: 1,
            }
        );
        assert_eq!(counts.total(), 4);
        assert_eq!(counts.active(), 3);
        assert_eq!(counts.count(Status::InReview), 1);
        assert_eq!(TaskCounts::from(&tasks[..]), counts);
        assert_eq!(TaskCounts::from_tasks(tasks.iter()), counts);
        assert_eq!(TaskCounts::default().total(), 0);
        assert_eq!(TaskCounts::default().active(), 0);
    }

    #[test]
    fn priority_counts_count_each_level_and_total() {
        let task = |priority| Task {
            id: None,
            project_id: 1,
            version_id: 1,
            name: String::new(),
            description: String::new(),
            status: Status::Todo,
            priority,
            created_at: String::new(),
            completed_at: None,
        };
        let tasks = [
            task(Priority::Low),
            task(Priority::High),
            task(Priority::High),
        ];
        let counts = PriorityCounts::of(&tasks);
        assert_eq!(
            counts,
            PriorityCounts {
                low: 1,
                medium: 0,
                high: 2,
            }
        );
        assert_eq!(counts.total(), 3);
        assert_eq!(counts.count(Priority::High), 2);
    }

    #[test]
    fn task_counts_serialize_with_the_wire_field_names() {
        let counts = TaskCounts {
            todo: 1,
            in_progress: 2,
            in_review: 3,
            done: 4,
        };
        let json = serde_json::to_value(counts).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "todo": 1,
                "in_progress": 2,
                "in_review": 3,
                "done": 4,
            })
        );
    }
}
