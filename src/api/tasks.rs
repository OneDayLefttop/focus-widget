//! Vikunja task and project data types plus request payloads.

use serde::{Deserialize, Serialize};

pub use crate::domain::session::parse_task_time as parse_task_time_opt;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Project {
    pub id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub hex_color: Option<String>,
    #[serde(default)]
    pub parent_project_id: Option<i64>,
    #[serde(default)]
    pub is_archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Task {
    pub id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub project_id: i64,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub start_date: Option<String>,
    #[serde(default)]
    pub end_date: Option<String>,
    #[serde(default)]
    pub identifier: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

impl Task {
    pub fn start_ms(&self) -> Option<i64> {
        parse_task_time_opt(self.start_date.as_deref())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreateTaskRequest {
    pub title: String,
    pub description: String,
    pub start_date: String,
    pub done: bool,
}

/// Response of `POST /projects/{project}/tasks`. Accepts `id` or `child_id`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreatedTask {
    #[serde(alias = "child_id")]
    pub id: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PatchTaskRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub done: Option<bool>,
}

impl PatchTaskRequest {
    pub fn finish(title: String, end_date: String) -> Self {
        Self {
            title: Some(title),
            end_date: Some(end_date),
            done: Some(true),
        }
    }
}
