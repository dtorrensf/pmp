// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later

use anyhow::Result;
use rmcp::ErrorData;
use rmcp::model::{
    ListResourceTemplatesResult, ListResourcesResult, ReadResourceResult, Resource,
    ResourceTemplate,
};

use crate::application;

use super::PmpServer;
use super::common::*;

impl PmpServer {
    pub async fn list_resources_page(
        &self,
        cursor: Option<&str>,
    ) -> Result<ListResourcesResult, ErrorData> {
        let resource = Resource::new(PROJECTS_URI, "projects")
            .with_description(
                "All user projects. Read this to see what projects the user is working on.",
            )
            .with_mime_type("application/json");
        let (resources, next_cursor) = paginate_page(vec![resource], cursor, RESOURCE_PAGE_SIZE)?;
        let mut result = ListResourcesResult::with_all_items(resources);
        result.next_cursor = next_cursor;
        Ok(result)
    }

    pub async fn list_resource_templates_page(
        &self,
        cursor: Option<&str>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        let templates = vec![
            ResourceTemplate::new(PROJECT_TEMPLATE, "project")
                .with_description("A single project by id. Use to get details about a specific project.")
                .with_mime_type("application/json"),
            ResourceTemplate::new(PROJECT_TASKS_TEMPLATE, "project_tasks")
                .with_description("Tasks for a project across all its versions. Use to see all tasks and their status for a specific project.")
                .with_mime_type("application/json"),
            ResourceTemplate::new(PROJECT_VERSIONS_TEMPLATE, "project_versions")
                .with_description("Versions of a project, open ones first. Use to see the release lines of a project and their status.")
                .with_mime_type("application/json"),
            ResourceTemplate::new(PROJECT_STATS_TEMPLATE, "project_stats")
                .with_description("Aggregate metrics of a project: counts, completion, ready vs blocked tasks, bottlenecks and recent activity. Use to assess progress before planning.")
                .with_mime_type("application/json"),
            ResourceTemplate::new(VERSION_TASKS_TEMPLATE, "version_tasks")
                .with_description("Tasks of one version. Use to see the work scheduled for a specific release.")
                .with_mime_type("application/json"),
            ResourceTemplate::new(VERSION_SUMMARIES_TEMPLATE, "version_summaries")
                .with_description("Summaries of a version after compaction. Use to review what was frozen.")
                .with_mime_type("application/json"),
            ResourceTemplate::new(VERSION_STATS_TEMPLATE, "version_stats")
                .with_description("Aggregate metrics of one version: counts, completion, ready vs blocked tasks, bottlenecks and recent activity. Use to assess a release before planning or compacting.")
                .with_mime_type("application/json"),
            ResourceTemplate::new(SUMMARY_TEMPLATE, "version_summary")
                .with_description("A single version summary by id, including its frozen snapshot.")
                .with_mime_type("application/json"),
        ];
        let (templates, next_cursor) = paginate_page(templates, cursor, RESOURCE_PAGE_SIZE)?;
        let mut result = ListResourceTemplatesResult::with_all_items(templates);
        result.next_cursor = next_cursor;
        Ok(result)
    }

    pub async fn read_resource(&self, uri: &str) -> Result<ReadResourceResult, ErrorData> {
        let repo = self.repo.clone();

        match uri {
            PROJECTS_URI => {
                let scope = self.project_id;
                read_json_resource(repo, self.timeout, uri, move |repo| {
                    let projects = application::projects::list(repo.as_ref())?;
                    Ok(projects
                        .into_iter()
                        .filter(|project| scope.is_none_or(|scope| project.id == Some(scope)))
                        .collect::<Vec<_>>())
                })
                .await
            }
            uri if uri.starts_with(VERSIONS_PREFIX) => {
                let tail = &uri[VERSIONS_PREFIX.len()..];
                if let Some(prefix) = tail.strip_suffix("/summaries") {
                    let id = prefix
                        .parse::<i64>()
                        .map_err(|_| ErrorData::invalid_params("invalid version id", None))?;
                    self.ensure_resource_version(id).await?;
                    read_json_resource(repo, self.timeout, uri, move |repo| {
                        application::summaries::list(repo.as_ref(), id)
                    })
                    .await
                } else if let Some(prefix) = tail.strip_suffix("/stats") {
                    let id = prefix
                        .parse::<i64>()
                        .map_err(|_| ErrorData::invalid_params("invalid version id", None))?;
                    self.ensure_resource_version(id).await?;
                    read_json_resource(repo, self.timeout, uri, move |repo| {
                        application::stats::version_stats(repo.as_ref(), id)
                    })
                    .await
                } else {
                    let id = tail
                        .strip_suffix("/tasks")
                        .ok_or_else(|| ErrorData::invalid_params("unsupported resource uri", None))?
                        .parse::<i64>()
                        .map_err(|_| ErrorData::invalid_params("invalid version id", None))?;
                    self.ensure_resource_version(id).await?;
                    read_json_resource(repo, self.timeout, uri, move |repo| {
                        application::tasks::list_by_version(repo.as_ref(), id)
                    })
                    .await
                }
            }
            uri if uri.starts_with(SUMMARIES_PREFIX) => {
                let id = uri[SUMMARIES_PREFIX.len()..]
                    .parse::<i64>()
                    .map_err(|_| ErrorData::invalid_params("invalid summary id", None))?;
                self.ensure_resource_summary(id).await?;
                read_json_resource(repo, self.timeout, uri, move |repo| {
                    application::summaries::get(repo.as_ref(), id)
                })
                .await
            }
            uri if uri.starts_with(PROJECTS_PREFIX) => {
                let tail = &uri[PROJECTS_PREFIX.len()..];
                if let Some(prefix) = tail.strip_suffix("/versions") {
                    let id = prefix
                        .parse::<i64>()
                        .map_err(|_| ErrorData::invalid_params("invalid project id", None))?;
                    self.ensure_resource_project(id)?;
                    read_json_resource(repo, self.timeout, uri, move |repo| {
                        application::versions::list(repo.as_ref(), id)
                    })
                    .await
                } else if let Some(prefix) = tail.strip_suffix("/tasks") {
                    let id = prefix
                        .parse::<i64>()
                        .map_err(|_| ErrorData::invalid_params("invalid project id", None))?;
                    self.ensure_resource_project(id)?;
                    read_json_resource(repo, self.timeout, uri, move |repo| {
                        application::tasks::list_by_project(repo.as_ref(), id)
                    })
                    .await
                } else if let Some(prefix) = tail.strip_suffix("/stats") {
                    let id = prefix
                        .parse::<i64>()
                        .map_err(|_| ErrorData::invalid_params("invalid project id", None))?;
                    self.ensure_resource_project(id)?;
                    read_json_resource(repo, self.timeout, uri, move |repo| {
                        application::stats::project_stats(repo.as_ref(), id)
                    })
                    .await
                } else {
                    let id = tail
                        .parse::<i64>()
                        .map_err(|_| ErrorData::invalid_params("invalid project id", None))?;
                    self.ensure_resource_project(id)?;
                    read_json_resource(repo, self.timeout, uri, move |repo| {
                        application::projects::get(repo.as_ref(), id)
                    })
                    .await
                }
            }
            _ => Err(ErrorData::invalid_params("unsupported resource uri", None)),
        }
    }

    fn ensure_resource_project(&self, project_id: i64) -> Result<(), ErrorData> {
        if self.project_id.is_some_and(|scope| scope != project_id) {
            return Err(resource_not_found());
        }
        Ok(())
    }

    async fn ensure_resource_version(&self, version_id: i64) -> Result<(), ErrorData> {
        let Some(scope) = self.project_id else {
            return Ok(());
        };
        let project_id = self
            .project_of_version(version_id)
            .await
            .map_err(hide_missing_resource)?;
        if scope != project_id {
            return Err(resource_not_found());
        }
        Ok(())
    }

    async fn ensure_resource_summary(&self, summary_id: i64) -> Result<(), ErrorData> {
        let Some(scope) = self.project_id else {
            return Ok(());
        };
        let (project_id, _) = self
            .project_of_summary(summary_id)
            .await
            .map_err(hide_missing_resource)?;
        if scope != project_id {
            return Err(resource_not_found());
        }
        Ok(())
    }

    /// Validates a subscription before storing it: the URI must follow one of
    /// the templates and, in a scoped server, belong to the scoped project.
    pub(super) async fn ensure_subscribable(&self, uri: &str) -> Result<(), ErrorData> {
        match parse_target(uri) {
            Some(ResourceTarget::Projects) => Ok(()),
            Some(ResourceTarget::Project(id)) => self.ensure_resource_project(id),
            Some(ResourceTarget::Version(id)) => self.ensure_resource_version(id).await,
            Some(ResourceTarget::Summary(id)) => self.ensure_resource_summary(id).await,
            None => Err(ErrorData::invalid_params("unsupported resource uri", None)),
        }
    }
}

enum ResourceTarget {
    Projects,
    Project(i64),
    Version(i64),
    Summary(i64),
}

fn parse_target(uri: &str) -> Option<ResourceTarget> {
    if uri == PROJECTS_URI {
        return Some(ResourceTarget::Projects);
    }
    if let Some(tail) = uri.strip_prefix(VERSIONS_PREFIX) {
        let id = tail
            .strip_suffix("/tasks")
            .or_else(|| tail.strip_suffix("/summaries"))
            .or_else(|| tail.strip_suffix("/stats"))?;
        return id.parse().ok().map(ResourceTarget::Version);
    }
    if let Some(tail) = uri.strip_prefix(SUMMARIES_PREFIX) {
        return tail.parse().ok().map(ResourceTarget::Summary);
    }
    if let Some(tail) = uri.strip_prefix(PROJECTS_PREFIX) {
        let id = tail
            .strip_suffix("/tasks")
            .or_else(|| tail.strip_suffix("/versions"))
            .or_else(|| tail.strip_suffix("/stats"))
            .unwrap_or(tail);
        return id.parse().ok().map(ResourceTarget::Project);
    }
    None
}

fn resource_not_found() -> ErrorData {
    ErrorData::new(
        rmcp::model::ErrorCode::RESOURCE_NOT_FOUND,
        RESOURCE_NOT_FOUND_MESSAGE,
        Some(serde_json::json!({ "code": "not_found" })),
    )
}

fn hide_missing_resource(error: ErrorData) -> ErrorData {
    if error.code == rmcp::model::ErrorCode::RESOURCE_NOT_FOUND {
        resource_not_found()
    } else {
        error
    }
}
