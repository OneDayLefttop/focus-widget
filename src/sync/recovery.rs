//! Pure helpers for crash recovery and multi-device conflict detection.

use std::collections::HashSet;

use uuid::Uuid;

use crate::api::client::ApiError;
use crate::api::tasks::Task;
use crate::domain::session::{TITLE_PREFIX, parse_marker};
use crate::sync::worker::OpenRecord;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReconcileResult {
    Found(i64),
    NotFound,
    Multiple,
    CheckFailed(ApiError),
}

/// Look through all readable tasks for the subtask created for `segment_id`.
/// Matching relies only on the description marker (session UUID + owner) and
/// the dedicated `[Focus]` title prefix - never on title keywords.
pub fn reconcile_create_match(tasks: &[Task], segment_id: Uuid, owner: &str) -> ReconcileResult {
    let mut found: Vec<i64> = Vec::new();
    for task in tasks {
        if !task.title.starts_with(TITLE_PREFIX) {
            continue;
        }
        let Some(marker) = parse_marker(&task.description) else {
            continue;
        };
        if marker.session == segment_id && marker.owner == owner && !found.contains(&task.id) {
            found.push(task.id);
        }
    }
    match found.len() {
        0 => ReconcileResult::NotFound,
        1 => ReconcileResult::Found(found[0]),
        _ => ReconcileResult::Multiple,
    }
}

/// Extract unfinished Focus Widget subtasks owned by this instance that are
/// not accounted for locally (not currently running on this process and not
/// already being closed by the local queue). Any returned record is an
/// "extra active segment" that needs user confirmation before a new segment
/// starts.
pub fn find_open_records(
    tasks: &[Task],
    owner: &str,
    accounted_sessions: &HashSet<Uuid>,
    local_active_session: Option<Uuid>,
) -> Vec<OpenRecord> {
    let mut records = Vec::new();
    for task in tasks {
        if task.done {
            continue;
        }
        if !task.title.starts_with(TITLE_PREFIX) {
            continue;
        }
        let Some(marker) = parse_marker(&task.description) else {
            continue;
        };
        if marker.owner != owner {
            continue;
        }
        if Some(marker.session) == local_active_session {
            continue;
        }
        if accounted_sessions.contains(&marker.session) {
            continue;
        }
        let started_at_ms = task.start_ms().unwrap_or(0);
        records.push(OpenRecord {
            session_id: marker.session,
            child_task_id: task.id,
            parent_id: marker.parent,
            project_id: task.project_id,
            started_at_ms,
            owner: marker.owner,
            title: task.title.clone(),
            identifier: task.identifier.clone(),
        });
    }
    records.sort_by(|a, b| {
        a.started_at_ms
            .cmp(&b.started_at_ms)
            .then(a.child_task_id.cmp(&b.child_task_id))
    });
    records
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::tasks::Task;
    use crate::domain::session::{SessionMarker, format_marker};

    fn focus_task(id: i64, session: Uuid, owner: &str, parent: i64, done: bool, start_ms: i64) -> Task {
        let marker = SessionMarker {
            session,
            owner: owner.into(),
            parent,
        };
        Task {
            id,
            title: format!("{TITLE_PREFIX} 09:00 · 计时中"),
            description: format_marker(&marker),
            project_id: 7,
            done,
            start_date: Some(crate::domain::session::format_utc(start_ms)),
            end_date: None,
            identifier: Some(format!("#{id}")),
            updated_at: None,
        }
    }

    #[test]
    fn reconcile_matches_by_session_uuid_only() {
        let session = Uuid::new_v4();
        let other = Uuid::new_v4();
        let tasks = vec![
            focus_task(1, other, "fw-a", 10, false, 0),
            focus_task(2, session, "fw-b", 10, false, 0),
        ];
        assert_eq!(reconcile_create_match(&tasks, session, "fw-a"), ReconcileResult::NotFound);
        assert_eq!(reconcile_create_match(&tasks, session, "fw-b"), ReconcileResult::Found(2));
    }

    #[test]
    fn reconcile_detects_duplicates() {
        let session = Uuid::new_v4();
        let tasks = vec![
            focus_task(1, session, "fw-a", 10, false, 0),
            focus_task(2, session, "fw-a", 10, false, 0),
        ];
        assert_eq!(reconcile_create_match(&tasks, session, "fw-a"), ReconcileResult::Multiple);
    }

    #[test]
    fn open_records_exclude_done_foreign_and_accounted() {
        let owner = "fw-me";
        let active = Uuid::new_v4();
        let accounted = Uuid::new_v4();
        let stray = Uuid::new_v4();
        let tasks = vec![
            focus_task(1, active, owner, 10, false, 1000),
            focus_task(2, accounted, owner, 10, false, 2000),
            focus_task(3, stray, owner, 10, false, 3000),
            focus_task(4, stray, "fw-other", 10, false, 4000),
            focus_task(5, Uuid::new_v4(), owner, 10, true, 5000),
        ];
        let mut accounted_set = HashSet::new();
        accounted_set.insert(accounted);
        let records = find_open_records(&tasks, owner, &accounted_set, Some(active));
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].child_task_id, 3);
        assert_eq!(records[0].parent_id, 10);
        assert_eq!(records[0].session_id, stray);
    }

    #[test]
    fn open_records_ignore_normal_tasks_and_foreign_markers() {
        let tasks = vec![
            Task {
                id: 1,
                title: "普通任务".into(),
                description: "focus-session=not-a-uuid owner=fw-me parent=1".into(),
                project_id: 1,
                done: false,
                start_date: None,
                end_date: None,
                identifier: None,
                updated_at: None,
            },
            Task {
                id: 2,
                title: "[Focus] 手工任务".into(),
                description: "普通描述".into(),
                project_id: 1,
                done: false,
                start_date: None,
                end_date: None,
                identifier: None,
                updated_at: None,
            },
        ];
        let records = find_open_records(&tasks, "fw-me", &HashSet::new(), None);
        assert!(records.is_empty());
    }
}
