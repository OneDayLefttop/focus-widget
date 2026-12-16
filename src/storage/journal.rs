//! SQLite journal used for crash recovery, pending-subtask synchronization
//! and catalogs (projects/tasks cache). Vikunja remains the primary store for
//! synchronized work time.

use std::path::Path;
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::Value;
use uuid::Uuid;

use crate::api::tasks::{Project, Task};
use crate::domain::timer::{TaskRef, TimerSnapshot};

#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    #[error("SQLite 错误：{0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("日志数据格式错误：{0}")]
    Json(#[from] serde_json::Error),
    #[error("无法创建日志目录：{0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Pending,
    Done,
    Uncertain,
}

impl StepState {
    pub fn as_str(self) -> &'static str {
        match self {
            StepState::Pending => "pending",
            StepState::Done => "done",
            StepState::Uncertain => "uncertain",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "done" => StepState::Done,
            "uncertain" => StepState::Uncertain,
            _ => StepState::Pending,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinishState {
    None,
    Pending,
    Done,
}

impl FinishState {
    pub fn as_str(self) -> &'static str {
        match self {
            FinishState::None => "none",
            FinishState::Pending => "pending",
            FinishState::Done => "done",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "pending" => FinishState::Pending,
            "done" => FinishState::Done,
            _ => FinishState::None,
        }
    }
}

/// One work segment => one Vikunja subtask. The three remote steps
/// (create, relation, finish) are tracked independently so a retry only
/// performs the missing steps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentRecord {
    pub segment_id: Uuid,
    pub parent: TaskRef,
    pub owner_id: String,
    pub started_at_ms: i64,
    pub ended_at_ms: Option<i64>,
    pub elapsed_ms: Option<u64>,
    pub round_prior_ms: u64,
    pub child_task_id: Option<i64>,
    pub create_state: StepState,
    pub relation_state: StepState,
    pub finish_state: FinishState,
    pub finish_title: Option<String>,
    pub create_error: Option<String>,
    pub relation_error: Option<String>,
    pub finish_error: Option<String>,
    pub attempts: u32,
}

impl SegmentRecord {
    pub fn new_running(
        segment_id: Uuid,
        parent: TaskRef,
        owner_id: String,
        started_at_ms: i64,
        round_prior_ms: u64,
    ) -> Self {
        Self {
            segment_id,
            parent,
            owner_id,
            started_at_ms,
            ended_at_ms: None,
            elapsed_ms: None,
            round_prior_ms,
            child_task_id: None,
            create_state: StepState::Pending,
            relation_state: StepState::Pending,
            finish_state: FinishState::None,
            finish_title: None,
            create_error: None,
            relation_error: None,
            finish_error: None,
            attempts: 0,
        }
    }

    /// True when a step can be submitted automatically right now.
    pub fn has_pending_step(&self) -> bool {
        match self.create_state {
            StepState::Pending => true,
            StepState::Uncertain => false,
            StepState::Done => match self.relation_state {
                StepState::Pending => true,
                StepState::Uncertain => false,
                StepState::Done => self.finish_state == FinishState::Pending,
            },
        }
    }

    pub fn has_uncertain_step(&self) -> bool {
        self.create_state == StepState::Uncertain || self.relation_state == StepState::Uncertain
    }

    /// Create + relation done (or adoption) => settled. Finish is optional
    /// while the segment is still running.
    pub fn is_settled(&self) -> bool {
        self.create_state == StepState::Done
            && self.relation_state == StepState::Done
            && self.finish_state != FinishState::Pending
    }

    /// Settled and not waiting on any step.
    pub fn is_clean(&self) -> bool {
        self.is_settled() && !self.has_uncertain_step()
    }

    pub fn first_error(&self) -> Option<&str> {
        self.create_error
            .as_deref()
            .or(self.relation_error.as_deref())
            .or(self.finish_error.as_deref())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingSummary {
    pub pending: usize,
    pub uncertain: usize,
    pub message: Option<String>,
}

impl PendingSummary {
    pub fn is_clean(&self) -> bool {
        self.pending == 0 && self.uncertain == 0
    }
}

pub struct Journal {
    conn: Connection,
}

const SEGMENT_COLUMNS: &str = "segment_id, parent_json, owner_id, started_at_ms, ended_at_ms, elapsed_ms, round_prior_ms, child_task_id, create_state, relation_state, finish_state, finish_title, create_error, relation_error, finish_error, attempts";

impl Journal {
    pub fn open(path: &Path) -> Result<Self, JournalError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let journal = Self { conn };
        journal.configure()?;
        Ok(journal)
    }

    pub fn open_in_memory() -> Result<Self, JournalError> {
        let conn = Connection::open_in_memory()?;
        let journal = Self { conn };
        journal.configure()?;
        Ok(journal)
    }

    fn configure(&self) -> Result<(), JournalError> {
        self.conn.busy_timeout(Duration::from_secs(5))?;
        self.conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS segments (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 segment_id TEXT NOT NULL UNIQUE,
                 parent_json TEXT NOT NULL,
                 owner_id TEXT NOT NULL,
                 started_at_ms INTEGER NOT NULL,
                 ended_at_ms INTEGER,
                 elapsed_ms INTEGER,
                 round_prior_ms INTEGER NOT NULL DEFAULT 0,
                 child_task_id INTEGER,
                 create_state TEXT NOT NULL DEFAULT 'pending',
                 relation_state TEXT NOT NULL DEFAULT 'pending',
                 finish_state TEXT NOT NULL DEFAULT 'none',
                 finish_title TEXT,
                 create_error TEXT,
                 relation_error TEXT,
                 finish_error TEXT,
                 attempts INTEGER NOT NULL DEFAULT 0,
                 updated_at_ms INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE IF NOT EXISTS projects_cache (
                 id INTEGER PRIMARY KEY,
                 json TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS tasks_cache (
                 id INTEGER PRIMARY KEY,
                 json TEXT NOT NULL
             );",
        )?;
        Ok(())
    }

    // ----- timer snapshot -------------------------------------------------

    pub fn save_timer_snapshot(&self, snapshot: &TimerSnapshot) -> Result<(), JournalError> {
        let json = serde_json::to_string(snapshot)?;
        self.conn.execute(
            "INSERT INTO meta(key, value) VALUES('timer_snapshot', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    pub fn clear_timer_snapshot(&self) -> Result<(), JournalError> {
        self.conn
            .execute("DELETE FROM meta WHERE key = 'timer_snapshot'", [])?;
        Ok(())
    }

    pub fn load_timer_snapshot(&self) -> Result<Option<TimerSnapshot>, JournalError> {
        let value: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'timer_snapshot'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match value {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    // ----- segments -------------------------------------------------------

    pub fn insert_segment(&self, rec: &SegmentRecord) -> Result<(), JournalError> {
        self.conn.execute(
            "INSERT INTO segments (segment_id, parent_json, owner_id, started_at_ms, ended_at_ms, elapsed_ms, round_prior_ms, child_task_id, create_state, relation_state, finish_state, finish_title, create_error, relation_error, finish_error, attempts, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            params![
                rec.segment_id.to_string(),
                serde_json::to_string(&rec.parent)?,
                rec.owner_id,
                rec.started_at_ms,
                rec.ended_at_ms,
                rec.elapsed_ms.map(|v| v as i64),
                rec.round_prior_ms as i64,
                rec.child_task_id,
                rec.create_state.as_str(),
                rec.relation_state.as_str(),
                rec.finish_state.as_str(),
                rec.finish_title,
                rec.create_error,
                rec.relation_error,
                rec.finish_error,
                rec.attempts as i64,
                now_ms(),
            ],
        )?;
        Ok(())
    }

    /// Insert or replace a segment that was adopted from a remote open record
    /// (create + relation are already done on the server).
    pub fn upsert_adopted_segment(&self, rec: &SegmentRecord) -> Result<(), JournalError> {
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT segment_id FROM segments WHERE segment_id = ?1",
                params![rec.segment_id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if existing.is_some() {
            self.update_segment(rec)
        } else {
            self.insert_segment(rec)
        }
    }

    pub fn update_segment(&self, rec: &SegmentRecord) -> Result<(), JournalError> {
        self.conn.execute(
            "UPDATE segments SET parent_json = ?2, owner_id = ?3, started_at_ms = ?4, ended_at_ms = ?5, elapsed_ms = ?6, round_prior_ms = ?7, child_task_id = ?8, create_state = ?9, relation_state = ?10, finish_state = ?11, finish_title = ?12, create_error = ?13, relation_error = ?14, finish_error = ?15, attempts = ?16, updated_at_ms = ?17 WHERE segment_id = ?1",
            params![
                rec.segment_id.to_string(),
                serde_json::to_string(&rec.parent)?,
                rec.owner_id,
                rec.started_at_ms,
                rec.ended_at_ms,
                rec.elapsed_ms.map(|v| v as i64),
                rec.round_prior_ms as i64,
                rec.child_task_id,
                rec.create_state.as_str(),
                rec.relation_state.as_str(),
                rec.finish_state.as_str(),
                rec.finish_title,
                rec.create_error,
                rec.relation_error,
                rec.finish_error,
                rec.attempts as i64,
                now_ms(),
            ],
        )?;
        Ok(())
    }

    fn row_to_segment(row: &Row<'_>) -> rusqlite::Result<SegmentRecord> {
        let segment_id: String = row.get(0)?;
        let parent_json: String = row.get(1)?;
        let elapsed: Option<i64> = row.get(5)?;
        let round_prior: i64 = row.get(6)?;
        let create_state: String = row.get(8)?;
        let relation_state: String = row.get(9)?;
        let finish_state: String = row.get(10)?;
        let attempts: i64 = row.get(15)?;
        let parent: TaskRef = serde_json::from_str(&parent_json).unwrap_or_else(|_| TaskRef {
            id: 0,
            project_id: 0,
            title: String::new(),
            project_title: String::new(),
            project_path: String::new(),
            identifier: None,
            project_color: None,
        });
        Ok(SegmentRecord {
            segment_id: Uuid::parse_str(&segment_id).unwrap_or_else(|_| Uuid::nil()),
            parent,
            owner_id: row.get(2)?,
            started_at_ms: row.get(3)?,
            ended_at_ms: row.get(4)?,
            elapsed_ms: elapsed.map(|v| v.max(0) as u64),
            round_prior_ms: round_prior.max(0) as u64,
            child_task_id: row.get(7)?,
            create_state: StepState::parse(&create_state),
            relation_state: StepState::parse(&relation_state),
            finish_state: FinishState::parse(&finish_state),
            finish_title: row.get(11)?,
            create_error: row.get(12)?,
            relation_error: row.get(13)?,
            finish_error: row.get(14)?,
            attempts: attempts.max(0) as u32,
        })
    }

    pub fn get_segment(&self, segment_id: Uuid) -> Result<Option<SegmentRecord>, JournalError> {
        let sql = format!(
            "SELECT {SEGMENT_COLUMNS} FROM segments WHERE segment_id = ?1"
        );
        let rec = self
            .conn
            .query_row(&sql, params![segment_id.to_string()], Self::row_to_segment)
            .optional()?;
        Ok(rec)
    }

    pub fn list_segments(&self) -> Result<Vec<SegmentRecord>, JournalError> {
        let sql = format!("SELECT {SEGMENT_COLUMNS} FROM segments ORDER BY seq ASC");
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], Self::row_to_segment)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Earliest segment that has a step which can be processed automatically.
    pub fn next_pending_segment(&self) -> Result<Option<SegmentRecord>, JournalError> {
        let segments = self.list_segments()?;
        Ok(segments.into_iter().find(|s| s.has_pending_step()))
    }

    pub fn pending_summary(&self) -> Result<PendingSummary, JournalError> {
        let segments = self.list_segments()?;
        let mut summary = PendingSummary::default();
        for segment in &segments {
            if segment.has_uncertain_step() {
                summary.uncertain += 1;
                if summary.message.is_none() {
                    summary.message = Some(uncertain_message(segment));
                }
            } else if segment.has_pending_step() {
                summary.pending += 1;
                if summary.message.is_none() {
                    summary.message = segment.first_error().map(str::to_string);
                }
            }
        }
        Ok(summary)
    }

    /// True when any recorded segment has not completed its remote settlement
    /// (create/relation/finish) or needs user confirmation. New segments must
    /// not start while this is true.
    pub fn has_unsettled(&self) -> Result<bool, JournalError> {
        Ok(self
            .list_segments()?
            .iter()
            .any(|s| s.has_pending_step() || s.has_uncertain_step()))
    }

    // ----- cache ----------------------------------------------------------

    pub fn save_projects_cache(&self, projects: &[Project]) -> Result<(), JournalError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM projects_cache", [])?;
        {
            let mut stmt = tx.prepare("INSERT INTO projects_cache(id, json) VALUES(?1, ?2)")?;
            for project in projects {
                stmt.execute(params![project.id, serde_json::to_string(project)?])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn save_tasks_cache(&self, tasks: &[Task]) -> Result<(), JournalError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM tasks_cache", [])?;
        {
            let mut stmt = tx.prepare("INSERT INTO tasks_cache(id, json) VALUES(?1, ?2)")?;
            for task in tasks {
                stmt.execute(params![task.id, serde_json::to_string(task)?])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn save_catalog_cache(
        &self,
        projects: &[Project],
        tasks: &[Task],
    ) -> Result<(), JournalError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM projects_cache", [])?;
        tx.execute("DELETE FROM tasks_cache", [])?;
        {
            let mut stmt = tx.prepare("INSERT INTO projects_cache(id, json) VALUES(?1, ?2)")?;
            for project in projects {
                stmt.execute(params![project.id, serde_json::to_string(project)?])?;
            }
            let mut stmt = tx.prepare("INSERT INTO tasks_cache(id, json) VALUES(?1, ?2)")?;
            for task in tasks {
                stmt.execute(params![task.id, serde_json::to_string(task)?])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_projects_cache(&self) -> Result<Vec<Project>, JournalError> {
        let mut stmt = self.conn.prepare("SELECT json FROM projects_cache ORDER BY id ASC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            let json = row?;
            if let Ok(project) = serde_json::from_str::<Project>(&json) {
                out.push(project);
            }
        }
        Ok(out)
    }

    pub fn load_tasks_cache(&self) -> Result<Vec<Task>, JournalError> {
        let mut stmt = self.conn.prepare("SELECT json FROM tasks_cache ORDER BY id ASC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            let json = row?;
            if let Ok(task) = serde_json::from_str::<Task>(&json) {
                out.push(task);
            }
        }
        Ok(out)
    }
}

fn uncertain_message(segment: &SegmentRecord) -> String {
    if segment.create_state == StepState::Uncertain {
        format!(
            "创建子任务的结果不确定（片段 {}）：请求可能已到达服务器，请先重新检查再决定是否重建。",
            segment.segment_id
        )
    } else if segment.relation_state == StepState::Uncertain {
        format!(
            "关联子任务的结果不确定（片段 {}）：请先复核任务关系再决定是否重试。",
            segment.segment_id
        )
    } else {
        "存在未完成的同步操作，请重试。".to_string()
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Helper to parse arbitrary JSON cache values in tests.
#[allow(dead_code)]
pub fn parse_json_value(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task_ref(id: i64) -> TaskRef {
        TaskRef {
            id,
            project_id: 7,
            title: "DuckDB 性能优化".into(),
            project_title: "数据平台".into(),
            project_path: "数据平台".into(),
            identifier: None,
            project_color: None,
        }
    }

    fn new_segment(id: Uuid) -> SegmentRecord {
        SegmentRecord::new_running(id, task_ref(1001), "fw-test".into(), 1_000, 0)
    }

    #[test]
    fn segment_lifecycle_only_retries_missing_steps() {
        let journal = Journal::open_in_memory().unwrap();
        let id = Uuid::new_v4();
        let mut rec = new_segment(id);
        journal.insert_segment(&rec).unwrap();
        assert!(journal.has_unsettled().unwrap());
        let next = journal.next_pending_segment().unwrap().unwrap();
        assert_eq!(next.segment_id, id);

        // creation done, relation pending
        rec.create_state = StepState::Done;
        rec.child_task_id = Some(1056);
        journal.update_segment(&rec).unwrap();
        let next = journal.next_pending_segment().unwrap().unwrap();
        assert_eq!(next.create_state, StepState::Done);

        // relation done -> no auto step until finish requested
        rec.relation_state = StepState::Done;
        journal.update_segment(&rec).unwrap();
        assert!(journal.next_pending_segment().unwrap().is_none());
        assert!(!journal.has_unsettled().unwrap());

        // finish pending -> patch only
        rec.finish_state = FinishState::Pending;
        rec.finish_title = Some("[Focus] 09:00–09:25 · 25 min".into());
        rec.ended_at_ms = Some(2_500_000);
        rec.elapsed_ms = Some(1_500_000);
        journal.update_segment(&rec).unwrap();
        let next = journal.next_pending_segment().unwrap().unwrap();
        assert_eq!(next.finish_state, FinishState::Pending);
        assert_eq!(next.child_task_id, Some(1056));

        rec.finish_state = FinishState::Done;
        journal.update_segment(&rec).unwrap();
        assert!(journal.next_pending_segment().unwrap().is_none());
        assert!(!journal.has_unsettled().unwrap());
        let stored = journal.get_segment(id).unwrap().unwrap();
        assert_eq!(stored.finish_title.as_deref(), Some("[Focus] 09:00–09:25 · 25 min"));
        assert_eq!(stored.parent.id, 1001);
    }

    #[test]
    fn uncertain_steps_are_not_picked_up_automatically() {
        let journal = Journal::open_in_memory().unwrap();
        let mut rec = new_segment(Uuid::new_v4());
        rec.create_state = StepState::Uncertain;
        journal.insert_segment(&rec).unwrap();
        assert!(journal.next_pending_segment().unwrap().is_none());
        let summary = journal.pending_summary().unwrap();
        assert_eq!(summary.uncertain, 1);
        assert!(summary.message.unwrap().contains("不确定"));
        assert!(journal.has_unsettled().unwrap());
    }

    #[test]
    fn snapshot_and_cache_round_trip() {
        let journal = Journal::open_in_memory().unwrap();
        assert!(journal.load_timer_snapshot().unwrap().is_none());
        let snapshot = TimerSnapshot::default();
        journal.save_timer_snapshot(&snapshot).unwrap();
        assert!(journal.load_timer_snapshot().unwrap().is_some());
        let projects = vec![Project {
            id: 1,
            title: "数据平台".into(),
            hex_color: Some("#4f8ef7".into()),
            parent_project_id: None,
            is_archived: false,
        }];
        let tasks = vec![Task {
            id: 10,
            title: "任务".into(),
            description: String::new(),
            project_id: 1,
            done: false,
            start_date: None,
            end_date: None,
            identifier: Some("DATA-10".into()),
            updated_at: None,
        }];
        journal.save_catalog_cache(&projects, &tasks).unwrap();
        assert_eq!(journal.load_projects_cache().unwrap(), projects);
        assert_eq!(journal.load_tasks_cache().unwrap(), tasks);
    }
}
