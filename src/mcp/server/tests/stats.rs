// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `get_project_stats` / `get_version_stats` and their resources.

use super::*;
use crate::db::repository::DependencyRepository;

struct StatsSeed {
    repo: Arc<StubRepository>,
    project_id: i64,
    version_id: i64,
    ready_task: i64,
}

fn seeded() -> StatsSeed {
    let repo = Arc::new(StubRepository::default());
    let project_id = repo.create_project("Alpha", "", None).unwrap().id.unwrap();
    let version_id = repo.default_version_id(project_id).unwrap();
    let done = repo
        .create_task(
            project_id,
            version_id,
            "Done",
            "",
            Status::Todo,
            Priority::High,
        )
        .unwrap();
    let ready_task = repo
        .create_task(
            project_id,
            version_id,
            "Ready",
            "",
            Status::Todo,
            Priority::Low,
        )
        .unwrap()
        .id
        .unwrap();
    let blocked_task = repo
        .create_task(
            project_id,
            version_id,
            "Blocked",
            "",
            Status::Todo,
            Priority::Medium,
        )
        .unwrap()
        .id
        .unwrap();
    repo.update_task_status(done.id.unwrap(), Status::Done)
        .unwrap();
    repo.add_dependency(blocked_task, ready_task).unwrap();
    StatsSeed {
        repo,
        project_id,
        version_id,
        ready_task,
    }
}

#[tokio::test]
async fn version_stats_tool_returns_counts_readiness_and_bottlenecks() {
    let seed = seeded();
    let result = call_tool(
        PmpServer::new(seed.repo.clone()),
        "get_version_stats",
        serde_json::json!({ "version_id": seed.version_id }),
    )
    .await
    .unwrap();
    assert_ne!(result.is_error, Some(true));
    assert!(result.structured_content.is_some());

    let value: serde_json::Value = serde_json::from_str(&tool_text(result)).unwrap();
    assert_eq!(value["project_id"], seed.project_id);
    assert_eq!(value["version_id"], seed.version_id);
    assert_eq!(value["stats"]["tasks"]["todo"], 2);
    assert_eq!(value["stats"]["tasks"]["done"], 1);
    assert_eq!(value["stats"]["total"], 3);
    assert_eq!(value["stats"]["completion_percent"], 33);
    assert_eq!(value["stats"]["priority"]["high"], 1);
    assert_eq!(value["stats"]["priority"]["medium"], 1);
    assert_eq!(value["stats"]["priority"]["low"], 1);
    assert_eq!(value["stats"]["ready"], 1);
    assert_eq!(value["stats"]["blocked"], 1);
    assert_eq!(value["stats"]["bottlenecks"][0]["task_id"], seed.ready_task);
    assert_eq!(value["stats"]["bottlenecks"][0]["dependents"], 1);
    assert_eq!(
        value["stats"]["recent_activity"]["days"],
        crate::application::stats::ACTIVITY_DAYS
    );
    assert_eq!(
        value["stats"]["recent_activity"]["completions"]
            .as_array()
            .unwrap()
            .len(),
        crate::application::stats::ACTIVITY_DAYS
    );
}

#[tokio::test]
async fn project_stats_tool_aggregates_every_version() {
    let seed = seeded();
    let other_version = seed
        .repo
        .create_version(seed.project_id, "v2", "")
        .unwrap()
        .id
        .unwrap();
    seed.repo
        .create_task(
            seed.project_id,
            other_version,
            "Elsewhere",
            "",
            Status::InProgress,
            Priority::Medium,
        )
        .unwrap();

    let result = call_tool(
        PmpServer::new(seed.repo.clone()),
        "get_project_stats",
        serde_json::json!({ "project_id": seed.project_id }),
    )
    .await
    .unwrap();
    assert_ne!(result.is_error, Some(true));
    let value: serde_json::Value = serde_json::from_str(&tool_text(result)).unwrap();
    assert_eq!(value["project_id"], seed.project_id);
    assert_eq!(value["versions"], 2);
    assert_eq!(value["stats"]["total"], 4);
    assert_eq!(value["stats"]["tasks"]["in_progress"], 1);
    assert_eq!(value["stats"]["blocked"], 1);
}

#[tokio::test]
async fn stats_tools_report_missing_records() {
    let (first, _) = server();
    let result = call_tool(
        first,
        "get_version_stats",
        serde_json::json!({ "version_id": 999 }),
    )
    .await
    .unwrap();
    assert_eq!(result.is_error, Some(true));
    assert_eq!(tool_text(result), "version not found");

    let (second, _) = server();
    let result = call_tool(
        second,
        "get_project_stats",
        serde_json::json!({ "project_id": 999 }),
    )
    .await
    .unwrap();
    assert_eq!(result.is_error, Some(true));
    assert_eq!(tool_text(result), "project not found");
}

#[tokio::test]
async fn stats_tools_respect_the_project_scope() {
    let seed = seeded();
    let other = seed
        .repo
        .create_project("Beta", "", None)
        .unwrap()
        .id
        .unwrap();
    let other_version = seed.repo.default_version_id(other).unwrap();
    let scoped = || PmpServer::new(seed.repo.clone()).with_project(seed.project_id);

    for (tool, arguments) in [
        (
            "get_project_stats",
            serde_json::json!({ "project_id": other }),
        ),
        (
            "get_version_stats",
            serde_json::json!({ "version_id": other_version }),
        ),
    ] {
        let error = call_tool(scoped(), tool, arguments).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::RESOURCE_NOT_FOUND, "{tool}");
    }

    let result = call_tool(
        scoped(),
        "get_version_stats",
        serde_json::json!({ "version_id": seed.version_id }),
    )
    .await
    .unwrap();
    assert_ne!(result.is_error, Some(true));
}

#[tokio::test]
async fn stats_resources_return_the_same_metrics_as_the_tools() {
    let seed = seeded();
    let server = PmpServer::new(seed.repo.clone());

    let tool = call_tool(
        PmpServer::new(seed.repo.clone()),
        "get_version_stats",
        serde_json::json!({ "version_id": seed.version_id }),
    )
    .await
    .unwrap();
    let from_tool: serde_json::Value = serde_json::from_str(&tool_text(tool)).unwrap();

    let resource = server
        .read_resource(&format!("pmp://versions/{}/stats", seed.version_id))
        .await
        .unwrap();
    let from_resource: serde_json::Value = serde_json::from_str(&resource_text(resource)).unwrap();
    assert_eq!(from_tool, from_resource);

    let resource = server
        .read_resource(&format!("pmp://projects/{}/stats", seed.project_id))
        .await
        .unwrap();
    let project: serde_json::Value = serde_json::from_str(&resource_text(resource)).unwrap();
    assert_eq!(project["project_id"], seed.project_id);
    assert_eq!(project["stats"]["total"], 3);
}

#[tokio::test]
async fn unknown_stats_resources_are_not_found() {
    let (server, _) = server();
    for uri in ["pmp://projects/999/stats", "pmp://versions/999/stats"] {
        let error = server.read_resource(uri).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::RESOURCE_NOT_FOUND, "{uri}");
    }
}
