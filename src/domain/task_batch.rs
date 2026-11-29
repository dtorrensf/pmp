// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Planning of a batch of new tasks (M5 `create_tasks_batch`).
//!
//! [`plan`] is the single place where a batch is validated. The repositories
//! call it inside their write transaction, so the checks see the same rows
//! that are written: a failing element rolls the whole batch back and the
//! error names the element that caused it.
//!
//! Dependencies between new tasks are written by key, which lets a plan refer
//! forwards and backwards. Existing tasks of the version are referenced by id.
//! Existing tasks cannot depend on new ones (the batch never edits them), so
//! a cycle can only close between new tasks and is detected here.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::domain::error::AppError;
use crate::domain::task::Priority;
use crate::domain::task_description::compose_description;
use crate::domain::validation::{
    MAX_NAME_LEN, validate_dependency_count, validate_name, validate_text,
};

/// Largest number of tasks accepted in one batch.
pub const MAX_BATCH_TASKS: usize = 500;

/// A dependency of a batch task: either the key of another task of the same
/// batch, or the id of an existing task of the same version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(untagged)]
pub enum BatchDependency {
    Key(String),
    Id(i64),
}

/// One new task of a batch, as received from a client. `key` is the client's
/// temporary name for the task; it only has to be unique within the batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskBatchItem {
    pub key: String,
    pub name: String,
    pub context: String,
    pub requirements: String,
    pub benefits: String,
    pub priority: Priority,
    pub depends_on: Vec<BatchDependency>,
}

/// Where a planned dependency points: another planned task (by its position in
/// the batch) or an existing task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannedDependency {
    Batch(usize),
    Existing(i64),
}

/// A validated task, ready to be inserted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTask {
    pub name: String,
    pub description: String,
    pub priority: Priority,
    /// Without duplicates, in the order the client listed them.
    pub depends_on: Vec<PlannedDependency>,
}

/// Validates a whole batch and resolves its dependencies.
///
/// `version_task_ids` are the ids of the tasks that already belong to the
/// target version. Returns one [`PlannedTask`] per item, in the same order.
/// Element failures are wrapped in [`AppError::BatchItem`] with the 0-based
/// index of the element; batch-level failures are plain validation errors.
pub fn plan(
    items: &[TaskBatchItem],
    version_task_ids: &HashSet<i64>,
) -> Result<Vec<PlannedTask>, AppError> {
    if items.is_empty() {
        return Err(AppError::Validation(
            "batch must contain at least one task".to_string(),
        ));
    }
    if items.len() > MAX_BATCH_TASKS {
        return Err(AppError::Validation(format!(
            "batch accepts at most {MAX_BATCH_TASKS} tasks"
        )));
    }
    let keys = key_indexes(items)?;
    let planned = items
        .iter()
        .enumerate()
        .map(|(index, item)| at(index, plan_item(item, &keys, version_task_ids)))
        .collect::<Result<Vec<_>, _>>()?;
    check_acyclic(&planned)?;
    Ok(planned)
}

/// Wraps a failure with the position of the element it belongs to.
fn at<T>(index: usize, result: Result<T, AppError>) -> Result<T, AppError> {
    result.map_err(|source| AppError::BatchItem {
        index,
        source: Box::new(source),
    })
}

/// Maps every key to its position. Duplicates are reported at the second
/// occurrence, so the first element that clashes is the one named.
fn key_indexes(items: &[TaskBatchItem]) -> Result<HashMap<&str, usize>, AppError> {
    let mut keys = HashMap::new();
    for (index, item) in items.iter().enumerate() {
        let check = if item.key.trim().is_empty() {
            Err(AppError::Validation("task key cannot be empty".to_string()))
        } else if item.key.len() > MAX_NAME_LEN {
            Err(AppError::Validation(format!(
                "task key cannot exceed {MAX_NAME_LEN} bytes"
            )))
        } else if keys.insert(item.key.as_str(), index).is_some() {
            Err(AppError::Validation(format!(
                "duplicate task key '{}'",
                item.key
            )))
        } else {
            Ok(())
        };
        at(index, check)?;
    }
    Ok(keys)
}

fn plan_item(
    item: &TaskBatchItem,
    keys: &HashMap<&str, usize>,
    version_task_ids: &HashSet<i64>,
) -> Result<PlannedTask, AppError> {
    validate_name("task", &item.name)?;
    validate_text("task", "context", &item.context)?;
    validate_text("task", "requirements", &item.requirements)?;
    validate_text("task", "benefits", &item.benefits)?;
    let description = compose_description(&item.context, &item.requirements, &item.benefits);
    validate_text("task", "description", &description)?;
    validate_dependency_count(item.depends_on.len())?;

    let mut depends_on: Vec<PlannedDependency> = Vec::with_capacity(item.depends_on.len());
    for dependency in &item.depends_on {
        let edge = match dependency {
            BatchDependency::Key(key) => {
                let position = keys
                    .get(key.as_str())
                    .ok_or_else(|| AppError::Validation(format!("unknown task key '{key}'")))?;
                PlannedDependency::Batch(*position)
            }
            BatchDependency::Id(id) => {
                if !version_task_ids.contains(id) {
                    return Err(AppError::Validation(format!(
                        "dependency {id} is not a task of this version"
                    )));
                }
                PlannedDependency::Existing(*id)
            }
        };
        if !depends_on.contains(&edge) {
            depends_on.push(edge);
        }
    }

    Ok(PlannedTask {
        name: item.name.clone(),
        description,
        priority: item.priority,
        depends_on,
    })
}

/// Rejects dependency cycles among the new tasks.
///
/// Tasks that can be ordered (every dependency comes before them) are peeled
/// off first, like Kahn's algorithm. What remains depends on a cycle; the
/// first remaining element, in batch order, that reaches itself is reported.
fn check_acyclic(planned: &[PlannedTask]) -> Result<(), AppError> {
    let count = planned.len();
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut incoming: Vec<Vec<usize>> = vec![Vec::new(); count];
    for (task, tail) in planned.iter().zip(outgoing.iter_mut()) {
        for dependency in &task.depends_on {
            if let PlannedDependency::Batch(depends_on) = dependency {
                tail.push(*depends_on);
            }
        }
    }
    for (task, deps) in outgoing.iter().enumerate() {
        for &depends_on in deps {
            incoming[depends_on].push(task);
        }
    }

    let mut pending: Vec<usize> = outgoing.iter().map(Vec::len).collect();
    let mut ready: Vec<usize> = (0..count).filter(|&i| pending[i] == 0).collect();
    let mut ordered = vec![false; count];
    while let Some(done) = ready.pop() {
        ordered[done] = true;
        for &dependent in &incoming[done] {
            pending[dependent] -= 1;
            if pending[dependent] == 0 {
                ready.push(dependent);
            }
        }
    }

    for index in (0..count).filter(|&i| !ordered[i]) {
        if reaches(&outgoing, index) {
            return Err(AppError::BatchItem {
                index,
                source: Box::new(AppError::DependencyCycle),
            });
        }
    }
    Ok(())
}

/// Whether `start` can reach itself following dependency edges.
fn reaches(outgoing: &[Vec<usize>], start: usize) -> bool {
    let mut visited = vec![false; outgoing.len()];
    let mut stack: Vec<usize> = outgoing[start].clone();
    while let Some(current) = stack.pop() {
        if current == start {
            return true;
        }
        if std::mem::replace(&mut visited[current], true) {
            continue;
        }
        stack.extend(&outgoing[current]);
    }
    false
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{BatchDependency, MAX_BATCH_TASKS, PlannedDependency, TaskBatchItem, plan};
    use crate::domain::error::AppError;
    use crate::domain::task::Priority;

    fn item(key: &str, depends_on: Vec<BatchDependency>) -> TaskBatchItem {
        TaskBatchItem {
            key: key.to_string(),
            name: format!("Task {key}"),
            context: "ctx".to_string(),
            requirements: "req".to_string(),
            benefits: "ben".to_string(),
            priority: Priority::Medium,
            depends_on,
        }
    }

    fn key(name: &str) -> BatchDependency {
        BatchDependency::Key(name.to_string())
    }

    fn no_existing() -> HashSet<i64> {
        HashSet::new()
    }

    /// Asserts a failure of the element at `index` with the given inner error.
    fn assert_item_error(
        result: Result<Vec<super::PlannedTask>, AppError>,
        index: usize,
    ) -> AppError {
        match result {
            Err(AppError::BatchItem { index: got, source }) => {
                assert_eq!(got, index, "wrong element named");
                *source
            }
            other => panic!("expected an item error at {index}, got {other:?}"),
        }
    }

    #[test]
    fn plans_sections_into_a_description_and_keeps_order() {
        let planned = plan(&[item("a", vec![]), item("b", vec![])], &no_existing()).unwrap();
        assert_eq!(planned.len(), 2);
        assert_eq!(planned[0].name, "Task a");
        assert!(planned[0].description.starts_with("## Context\n\nctx"));
        assert_eq!(planned[1].name, "Task b");
    }

    #[test]
    fn empty_and_oversized_batches_are_rejected_without_an_index() {
        assert!(matches!(
            plan(&[], &no_existing()),
            Err(AppError::Validation(_))
        ));
        let too_many: Vec<TaskBatchItem> = (0..=MAX_BATCH_TASKS)
            .map(|i| item(&format!("k{i}"), vec![]))
            .collect();
        assert!(matches!(
            plan(&too_many, &no_existing()),
            Err(AppError::Validation(_))
        ));
    }

    #[test]
    fn invalid_name_is_reported_at_its_index() {
        let mut bad = item("b", vec![]);
        bad.name = "   ".to_string();
        let error = assert_item_error(plan(&[item("a", vec![]), bad], &no_existing()), 1);
        assert_eq!(error.code().as_str(), "validation");
    }

    #[test]
    fn oversized_section_is_reported_at_its_index() {
        let mut bad = item("a", vec![]);
        bad.requirements = "x".repeat(crate::domain::validation::MAX_TEXT_LEN + 1);
        let error = assert_item_error(plan(&[bad], &no_existing()), 0);
        assert_eq!(error.code().as_str(), "validation");
    }

    #[test]
    fn blank_and_duplicate_keys_are_reported_at_the_offending_element() {
        let blank = item("  ", vec![]);
        assert_item_error(plan(&[item("a", vec![]), blank], &no_existing()), 1);

        let duplicate = item("a", vec![]);
        let error = assert_item_error(
            plan(
                &[item("a", vec![]), item("b", vec![]), duplicate],
                &no_existing(),
            ),
            2,
        );
        assert!(error.to_string().contains("duplicate task key"));
    }

    #[test]
    fn unknown_key_and_foreign_id_are_rejected() {
        let unknown = item("a", vec![key("nope")]);
        assert_item_error(plan(&[unknown], &no_existing()), 0);

        let foreign = item("a", vec![BatchDependency::Id(42)]);
        let error = assert_item_error(plan(&[foreign], &no_existing()), 0);
        assert_eq!(error.code().as_str(), "validation");

        let existing: HashSet<i64> = [42].into_iter().collect();
        let own = item("a", vec![BatchDependency::Id(42)]);
        let planned = plan(&[own], &existing).unwrap();
        assert_eq!(planned[0].depends_on, vec![PlannedDependency::Existing(42)]);
    }

    #[test]
    fn forward_references_and_duplicate_edges_resolve() {
        let items = [
            item("a", vec![key("b"), key("b"), BatchDependency::Id(7)]),
            item("b", vec![]),
        ];
        let existing: HashSet<i64> = [7].into_iter().collect();
        let planned = plan(&items, &existing).unwrap();
        assert_eq!(
            planned[0].depends_on,
            vec![PlannedDependency::Batch(1), PlannedDependency::Existing(7)]
        );
    }

    #[test]
    fn two_task_cycle_is_reported_at_the_first_task_of_the_cycle() {
        let items = [item("a", vec![key("b")]), item("b", vec![key("a")])];
        let error = assert_item_error(plan(&items, &no_existing()), 0);
        assert_eq!(error.code().as_str(), "dependency_cycle");
    }

    #[test]
    fn self_dependency_is_a_cycle_at_its_own_index() {
        let items = [item("a", vec![]), item("b", vec![key("b")])];
        let error = assert_item_error(plan(&items, &no_existing()), 1);
        assert_eq!(error.code().as_str(), "dependency_cycle");
    }

    #[test]
    fn tasks_that_only_depend_on_a_cycle_are_not_blamed() {
        // 0 depends on the cycle 1 <-> 2 but is not part of it.
        let items = [
            item("top", vec![key("c1")]),
            item("c1", vec![key("c2")]),
            item("c2", vec![key("c1")]),
        ];
        let error = assert_item_error(plan(&items, &no_existing()), 1);
        assert_eq!(error.code().as_str(), "dependency_cycle");
    }

    #[test]
    fn long_chains_without_cycles_are_accepted() {
        let items: Vec<TaskBatchItem> = (0..200)
            .map(|i| {
                let deps = if i == 0 {
                    vec![]
                } else {
                    vec![key(&format!("k{}", i - 1))]
                };
                item(&format!("k{i}"), deps)
            })
            .collect();
        let planned = plan(&items, &no_existing()).unwrap();
        assert_eq!(planned.len(), 200);
        assert_eq!(planned[199].depends_on, vec![PlannedDependency::Batch(198)]);
    }

    #[test]
    fn existing_tasks_never_close_a_cycle_with_new_ones() {
        // New task depends on an existing one; the existing one has no edge
        // back to the batch, so there is nothing to detect.
        let existing: HashSet<i64> = [1, 2].into_iter().collect();
        let items = [
            item("a", vec![BatchDependency::Id(1)]),
            item("b", vec![key("a"), BatchDependency::Id(2)]),
        ];
        assert!(plan(&items, &existing).is_ok());
    }
}
