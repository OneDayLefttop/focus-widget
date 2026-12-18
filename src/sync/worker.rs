//! Serialized background sync worker.
//!
//! A single dedicated Tokio runtime thread receives commands from the GPUI
//! foreground through an unbounded channel and publishes results through an
//! async-channel receiver. All writes (create subtask, create relation,
//! finish subtask) are submitted strictly one at a time. Each step is persisted
//! in the SQLite journal before it is sent, so retries only perform missing
//! steps and never blindly repeat a POST whose result is unknown.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_channel::{Sender, unbounded as async_unbounded};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use uuid::Uuid;

use crate::api::client::{
    ApiClient, ApiError, ConnectionReport, normalize_api_url, test_connection,
};
use crate::api::relations::relation_has_child;
use crate::api::tasks::{PatchTaskRequest, Project, Task};
use crate::domain::session::{
    SessionMarker, format_utc, local_datetime, parse_task_time, segment_title,
};
use crate::domain::timer::{ReviewDecision, SyncState, TimerSnapshot};
use crate::secret::SecretString;
use crate::storage::journal::{FinishState, Journal, SegmentRecord, StepState};
use crate::sync::recovery::{ReconcileResult, find_open_records, reconcile_create_match};

const INITIAL_BACKOFF: Duration = Duration::from_secs(5);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// Connection parameters for the active Vikunja instance.
#[derive(Clone, Debug)]
pub struct InstanceConnection {
    pub instance_id: String,
    pub api_url: String,
    pub allow_loopback_http: bool,
    pub owner_id: String,
    pub token: SecretString,
}

/// An unfinished Focus Widget subtask owned by this instance that is not
/// tracked by the local process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenRecord {
    pub session_id: Uuid,
    pub child_task_id: i64,
    pub parent_id: i64,
    pub project_id: i64,
    pub started_at_ms: i64,
    pub owner: String,
    pub title: String,
    pub identifier: Option<String>,
}

/// Why the worker should look for extra open records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckPurpose {
    Startup,
    FocusGained,
    SwitchTask(i64),
}

/// A stray open record the user confirmed to close at a specific time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloseDecision {
    pub session_id: Option<Uuid>,
    pub child_task_id: i64,
    /// Parent task id, used to look up its title when it is not known yet.
    pub parent_id: Option<i64>,
    /// Parent title when already known (e.g. the locally active segment).
    pub parent_title: Option<String>,
    pub started_at_ms: i64,
    pub ended_at_ms: i64,
}

pub enum WorkerCommand {
    /// Set (or clear) the active instance. Rebuilds the HTTP client and touches
    /// no pending work by itself; callers send Retry to start draining.
    Configure {
        conn: Option<InstanceConnection>,
        journal: Arc<Mutex<Journal>>,
    },
    StartSegment {
        record: SegmentRecord,
        snapshot: TimerSnapshot,
    },
    FinishSegment {
        segment_id: Uuid,
        ended_at_ms: i64,
        elapsed_ms: u64,
        title: String,
        snapshot: TimerSnapshot,
    },
    /// Settle a pending absence interval. The decision and the fixed end are
    /// persisted in one journal transaction before the remote PATCH is sent.
    SettleReview {
        segment_id: Uuid,
        decision: ReviewDecision,
        decision_version: u32,
        ended_at_ms: i64,
        elapsed_ms: u64,
        title: String,
        snapshot: TimerSnapshot,
        continue_after: bool,
        click_ms: Option<i64>,
    },
    PersistSnapshot {
        snapshot: TimerSnapshot,
    },
    Retry,
    RefreshCatalog {
        request_id: u64,
    },
    TestConnection {
        request_id: u64,
        url: String,
        token: SecretString,
        allow_loopback_http: bool,
    },
    CheckActive {
        request_id: u64,
        purpose: CheckPurpose,
        local_active_session: Option<Uuid>,
    },
    ResolveActive {
        request_id: u64,
        close: Vec<CloseDecision>,
    },
    RecheckCreate {
        segment_id: Uuid,
    },
    ConfirmResendCreate {
        segment_id: Uuid,
    },
    ConfirmRetryRelation {
        segment_id: Uuid,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    SyncStatus {
        state: SyncState,
        pending: usize,
        uncertain: usize,
        message: Option<String>,
    },
    CatalogProjects {
        request_id: u64,
        projects: Vec<Project>,
    },
    CatalogTasksPage {
        request_id: u64,
        page: u32,
        total_pages: Option<u32>,
        tasks: Vec<Task>,
        done: bool,
    },
    CatalogDone {
        request_id: u64,
    },
    CatalogError {
        request_id: u64,
        message: String,
    },
    ConnectionResult {
        request_id: u64,
        report: ConnectionReport,
    },
    ActiveCheckResult {
        request_id: u64,
        purpose: CheckPurpose,
        local_active_session: Option<Uuid>,
        open_records: Vec<OpenRecord>,
        error: Option<ApiError>,
    },
    ResolveResult {
        request_id: u64,
        failed: Vec<String>,
    },
    CreateUncertain {
        segment_id: Uuid,
        checked_not_found: bool,
        error: Option<String>,
    },
    RelationUncertain {
        segment_id: Uuid,
        error: Option<String>,
    },
    /// Result of settling an absence interval.
    ReviewSettled {
        segment_id: Uuid,
        ok: bool,
        duplicate: bool,
        error: Option<String>,
    },
    /// The remote child task was modified and must not be overwritten.
    ReviewConflict {
        message: String,
    },
}

pub struct WorkerHandle {
    cmd_tx: UnboundedSender<WorkerCommand>,
    pub events: async_channel::Receiver<WorkerEvent>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl WorkerHandle {
    pub fn send(&self, command: WorkerCommand) -> bool {
        self.cmd_tx.send(command).is_ok()
    }

    /// Ask the worker to stop and wait for its thread (used by tests and
    /// orderly shutdown; the app may also simply exit).
    pub fn shutdown(&mut self) {
        let _ = self.cmd_tx.send(WorkerCommand::Shutdown);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(WorkerCommand::Shutdown);
    }
}

pub fn spawn_worker(journal: Arc<Mutex<Journal>>) -> WorkerHandle {
    let (cmd_tx, cmd_rx) = unbounded_channel();
    let (event_tx, event_rx) = async_unbounded();
    let join = std::thread::Builder::new()
        .name("focus-sync".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    log::error!("failed to start sync runtime: {err}");
                    return;
                }
            };
            runtime.block_on(worker_main(journal, cmd_rx, event_tx));
        })
        .ok();
    WorkerHandle {
        cmd_tx,
        events: event_rx,
        join,
    }
}

struct WorkerState {
    journal: Arc<Mutex<Journal>>,
    events: Sender<WorkerEvent>,
    conn: Option<InstanceConnection>,
    client: Option<ApiClient>,
    next_retry: Option<tokio::time::Instant>,
    backoff: Duration,
    /// Segments for which a re-check confirmed that no remote task exists;
    /// only these may be resent after an uncertain creation.
    recheck_ok: HashSet<Uuid>,
    /// Review settlements whose PATCH is still pending; when the finish step
    /// eventually completes, a `ReviewSettled` event is emitted.
    reviews_in_flight: HashSet<Uuid>,
}

impl WorkerState {
    fn emit(&self, event: WorkerEvent) {
        let _ = self.events.try_send(event);
    }

    fn with_journal<R>(&self, f: impl FnOnce(&Journal) -> R) -> R {
        let guard = self.journal.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        f(&guard)
    }

    fn summary(&self) -> Option<crate::storage::journal::PendingSummary> {
        self.with_journal(|j| j.pending_summary().ok())
    }

    fn emit_status(&self, state: SyncState, message: Option<String>) {
        let summary = self.summary().unwrap_or_default();
        let message = message.or(summary.message);
        self.emit(WorkerEvent::SyncStatus {
            state,
            pending: summary.pending,
            uncertain: summary.uncertain,
            message,
        });
    }

    fn emit_final_status(&self) {
        let summary = self.summary().unwrap_or_default();
        let state = if summary.uncertain > 0 {
            SyncState::Conflict
        } else if summary.pending > 0 {
            SyncState::Pending
        } else {
            SyncState::Clean
        };
        self.emit(WorkerEvent::SyncStatus {
            state,
            pending: summary.pending,
            uncertain: summary.uncertain,
            message: summary.message,
        });
    }
}

async fn worker_main(
    journal: Arc<Mutex<Journal>>,
    mut rx: UnboundedReceiver<WorkerCommand>,
    events: Sender<WorkerEvent>,
) {
    let mut state = WorkerState {
        journal,
        events,
        conn: None,
        client: None,
        next_retry: None,
        backoff: INITIAL_BACKOFF,
        recheck_ok: HashSet::new(),
        reviews_in_flight: HashSet::new(),
    };
    loop {
        let sleep_until = state
            .next_retry
            .unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(86_400));
        let retry_sleep = tokio::time::sleep_until(sleep_until);
        tokio::pin!(retry_sleep);
        let command = tokio::select! {
            command = rx.recv() => command,
            _ = &mut retry_sleep, if state.next_retry.is_some() => {
                state.next_retry = None;
                drain(&mut state).await;
                continue;
            }
        };
        let Some(command) = command else { break };
        if !handle_command(&mut state, command).await {
            break;
        }
    }
}

async fn handle_command(state: &mut WorkerState, command: WorkerCommand) -> bool {
    match command {
        WorkerCommand::Shutdown => return false,
        WorkerCommand::Configure { conn, journal } => {
            state.journal = journal;
            configure(state, conn);
            state.emit_final_status();
        }
        WorkerCommand::StartSegment { record, snapshot } => {
            save_snapshot(state, &snapshot);
            if let Err(err) = state.with_journal(|j| j.insert_segment(&record)) {
                log::error!("failed to persist start segment: {err}");
            }
            drain(state).await;
        }
        WorkerCommand::FinishSegment {
            segment_id,
            ended_at_ms,
            elapsed_ms,
            title,
            snapshot,
        } => {
            save_snapshot(state, &snapshot);
            let updated = state.with_journal(|j| {
                let Ok(Some(mut rec)) = j.get_segment(segment_id) else {
                    return false;
                };
                rec.ended_at_ms = Some(ended_at_ms);
                rec.elapsed_ms = Some(elapsed_ms);
                rec.finish_title = Some(title);
                rec.finish_state = FinishState::Pending;
                rec.finish_error = None;
                let _ = j.update_segment(&rec);
                true
            });
            if !updated {
                log::warn!("finish requested for unknown segment {segment_id}");
            }
            drain(state).await;
        }
        WorkerCommand::SettleReview {
            segment_id,
            decision,
            decision_version,
            ended_at_ms,
            elapsed_ms,
            title,
            snapshot,
            continue_after,
            click_ms,
        } => {
            save_snapshot(state, &snapshot);
            settle_review(
                state,
                segment_id,
                decision,
                decision_version,
                ended_at_ms,
                elapsed_ms,
                title,
                continue_after,
                click_ms,
            )
            .await;
        }
        WorkerCommand::PersistSnapshot { snapshot } => {
            save_snapshot(state, &snapshot);
        }
        WorkerCommand::Retry => {
            state.backoff = INITIAL_BACKOFF;
            state.next_retry = None;
            drain(state).await;
        }
        WorkerCommand::TestConnection {
            request_id,
            url,
            token,
            allow_loopback_http,
        } => {
            // Run independently so a slow connection test never blocks sync.
            let events = state.events.clone();
            tokio::spawn(async move {
                let report = test_connection(&url, &token, allow_loopback_http).await;
                let _ = events
                    .send(WorkerEvent::ConnectionResult { request_id, report })
                    .await;
            });
        }
        WorkerCommand::RefreshCatalog { request_id } => {
            refresh_catalog(state, request_id).await;
        }
        WorkerCommand::CheckActive {
            request_id,
            purpose,
            local_active_session,
        } => {
            check_active(state, request_id, purpose, local_active_session).await;
        }
        WorkerCommand::ResolveActive { request_id, close } => {
            resolve_active(state, request_id, close).await;
        }
        WorkerCommand::RecheckCreate { segment_id } => {
            recheck_create(state, segment_id).await;
        }
        WorkerCommand::ConfirmResendCreate { segment_id } => {
            if !state.recheck_ok.remove(&segment_id) {
                state.emit(WorkerEvent::CreateUncertain {
                    segment_id,
                    checked_not_found: false,
                    error: Some("请先重新检查服务器结果，确认未创建后才能重新创建。".into()),
                });
                return true;
            }
            let changed = state.with_journal(|j| {
                let Ok(Some(mut rec)) = j.get_segment(segment_id) else {
                    return false;
                };
                if rec.create_state != StepState::Uncertain {
                    return false;
                }
                rec.create_state = StepState::Pending;
                rec.create_error = None;
                let _ = j.update_segment(&rec);
                true
            });
            if changed {
                state.backoff = INITIAL_BACKOFF;
                state.next_retry = None;
                drain(state).await;
            }
        }
        WorkerCommand::ConfirmRetryRelation { segment_id } => {
            let changed = state.with_journal(|j| {
                let Ok(Some(mut rec)) = j.get_segment(segment_id) else {
                    return false;
                };
                if rec.relation_state != StepState::Uncertain {
                    return false;
                }
                rec.relation_state = StepState::Pending;
                rec.relation_error = None;
                let _ = j.update_segment(&rec);
                true
            });
            if changed {
                state.backoff = INITIAL_BACKOFF;
                state.next_retry = None;
                drain(state).await;
            }
        }
    }
    true
}

fn configure(state: &mut WorkerState, conn: Option<InstanceConnection>) {
    state.conn = conn;
    state.client = None;
    state.next_retry = None;
    state.backoff = INITIAL_BACKOFF;
    state.recheck_ok.clear();
    let Some(conn) = state.conn.as_ref() else {
        return;
    };
    match normalize_api_url(&conn.api_url, conn.allow_loopback_http)
        .and_then(|url| ApiClient::new(url, conn.token.clone()))
    {
        Ok(client) => state.client = Some(client),
        Err(err) => {
            state.emit_status(SyncState::Pending, Some(err.to_string()));
        }
    }
}

fn save_snapshot(state: &WorkerState, snapshot: &TimerSnapshot) {
    if let Err(err) = state.with_journal(|j| j.save_timer_snapshot(snapshot)) {
        log::error!("failed to persist timer snapshot: {err}");
    }
}

fn save_segment(state: &WorkerState, rec: &SegmentRecord) {
    if let Err(err) = state.with_journal(|j| j.update_segment(rec)) {
        log::error!("failed to persist segment: {err}");
    }
}

enum StepOutcome {
    Progressed,
    Conflict,
    Retry,
}

async fn drain(state: &mut WorkerState) {
    let Some(client) = state.client.clone() else {
        return;
    };
    let has_pending = state
        .with_journal(|j| j.next_pending_segment().ok().flatten().is_some());
    if !has_pending {
        state.emit_final_status();
        state.next_retry = None;
        if state.summary().map(|s| s.is_clean()).unwrap_or(false) {
            state.backoff = INITIAL_BACKOFF;
        }
        return;
    }
    // UI shows "同步中" while requests are in flight.
    if let Some(summary) = state.summary() {
        state.emit(WorkerEvent::SyncStatus {
            state: SyncState::Sending,
            pending: summary.pending,
            uncertain: summary.uncertain,
            message: None,
        });
    }
    loop {
        let Some(rec) = state.with_journal(|j| j.next_pending_segment().ok().flatten()) else {
            break;
        };
        match process_segment_step(&mut *state, &client, rec).await {
            StepOutcome::Progressed => continue,
            StepOutcome::Conflict | StepOutcome::Retry => break,
        }
    }
    state.emit_final_status();
    let summary = state.summary().unwrap_or_default();
    if summary.pending > 0 && summary.uncertain == 0 && state.client.is_some() {
        state.next_retry = Some(tokio::time::Instant::now() + state.backoff);
        state.backoff = (state.backoff * 2).min(MAX_BACKOFF);
    } else {
        state.next_retry = None;
        if summary.is_clean() {
            state.backoff = INITIAL_BACKOFF;
        }
    }
}

async fn process_segment_step(
    state: &mut WorkerState,
    client: &ApiClient,
    mut rec: SegmentRecord,
) -> StepOutcome {
    // Step 1: create the subtask.
    if rec.create_state == StepState::Pending {
        let title = segment_title(&rec.parent.title, rec.started_at_ms, None, 0);
        let marker = SessionMarker {
            session: rec.segment_id,
            owner: rec.owner_id.clone(),
            parent: rec.parent.id,
        };
        return match client
            .create_segment_task(&rec.parent, &marker, &title, rec.started_at_ms)
            .await
        {
            Ok(created) => {
                rec.child_task_id = Some(created.id);
                rec.create_state = StepState::Done;
                rec.create_error = None;
                rec.attempts = rec.attempts.saturating_add(1);
                save_segment(state, &rec);
                StepOutcome::Progressed
            }
            Err(err) => {
                rec.attempts = rec.attempts.saturating_add(1);
                rec.create_error = Some(err.to_string());
                if err.is_uncertain_transport() {
                    // The POST may have reached the server: reconcile by the
                    // session UUID before deciding what to do next.
                    match reconcile_remote_create(client, rec.segment_id, &rec.owner_id).await {
                        ReconcileResult::Found(id) => {
                            rec.child_task_id = Some(id);
                            rec.create_state = StepState::Done;
                            rec.create_error = None;
                            save_segment(state, &rec);
                            StepOutcome::Progressed
                        }
                        ReconcileResult::NotFound => {
                            rec.create_state = StepState::Uncertain;
                            save_segment(state, &rec);
                            state.recheck_ok.insert(rec.segment_id);
                            state.emit(WorkerEvent::CreateUncertain {
                                segment_id: rec.segment_id,
                                checked_not_found: true,
                                error: Some(err.to_string()),
                            });
                            StepOutcome::Conflict
                        }
                        ReconcileResult::Multiple => {
                            rec.create_state = StepState::Uncertain;
                            rec.create_error = Some(
                                "找到多条相同 session 的任务，请先在 Vikunja 中检查并处理。".into(),
                            );
                            save_segment(state, &rec);
                            state.emit(WorkerEvent::CreateUncertain {
                                segment_id: rec.segment_id,
                                checked_not_found: false,
                                error: rec.create_error.clone(),
                            });
                            StepOutcome::Conflict
                        }
                        ReconcileResult::CheckFailed(check_err) => {
                            rec.create_state = StepState::Uncertain;
                            rec.create_error = Some(format!(
                                "{}；复核失败：{}",
                                err.short_message(),
                                check_err.short_message()
                            ));
                            save_segment(state, &rec);
                            state.emit(WorkerEvent::CreateUncertain {
                                segment_id: rec.segment_id,
                                checked_not_found: false,
                                error: rec.create_error.clone(),
                            });
                            StepOutcome::Conflict
                        }
                    }
                } else {
                    save_segment(state, &rec);
                    StepOutcome::Retry
                }
            }
        };
    }

    // Step 2: relation parent -> child.
    if rec.relation_state == StepState::Pending && rec.create_state == StepState::Done {
        let Some(child_id) = rec.child_task_id else {
            rec.create_state = StepState::Uncertain;
            rec.create_error = Some("缺少已创建子任务的 ID，无法建立关联。".into());
            save_segment(state, &rec);
            return StepOutcome::Conflict;
        };
        let result = client.create_relation(rec.parent.id, child_id).await;
        let treated_as_done = matches!(result, Ok(()))
            || matches!(&result, Err(ApiError::Http { status: 409, .. }));
        if treated_as_done {
            rec.relation_state = StepState::Done;
            rec.relation_error = None;
            rec.attempts = rec.attempts.saturating_add(1);
            save_segment(state, &rec);
            return StepOutcome::Progressed;
        }
        let err = result.err().unwrap_or(ApiError::Parse {
            message: "未知的关联错误".into(),
        });
        rec.attempts = rec.attempts.saturating_add(1);
        rec.relation_error = Some(err.to_string());
        if err.is_uncertain_transport() {
            // Read the relations back to verify whether the POST succeeded.
            match client.get_relations(rec.parent.id).await {
                Ok(relations) => {
                    if relation_has_child(&relations, rec.parent.id, child_id) {
                        rec.relation_state = StepState::Done;
                        rec.relation_error = None;
                        save_segment(state, &rec);
                        return StepOutcome::Progressed;
                    }
                    // Confirmed absent: retrying the relation POST is safe.
                    save_segment(state, &rec);
                    return StepOutcome::Retry;
                }
                Err(check_err) => {
                    rec.relation_state = StepState::Uncertain;
                    rec.relation_error = Some(format!(
                        "关联超时且复核失败：{}",
                        check_err.short_message()
                    ));
                    save_segment(state, &rec);
                    state.emit(WorkerEvent::RelationUncertain {
                        segment_id: rec.segment_id,
                        error: rec.relation_error.clone(),
                    });
                    return StepOutcome::Conflict;
                }
            }
        }
        save_segment(state, &rec);
        return StepOutcome::Retry;
    }

    // Step 3: finish the subtask (PATCH only this child).
    if rec.create_state == StepState::Done
        && rec.relation_state == StepState::Done
        && rec.finish_state == FinishState::Pending
    {
        let Some(child_id) = rec.child_task_id else {
            rec.finish_error = Some("缺少子任务 ID，无法完成结算。".into());
            save_segment(state, &rec);
            return StepOutcome::Retry;
        };
        let title = rec.finish_title.clone().unwrap_or_else(|| {
            segment_title(
                &rec.parent.title,
                rec.started_at_ms,
                rec.ended_at_ms,
                rec.elapsed_ms.unwrap_or(0),
            )
        });
        let end_ms = rec.ended_at_ms.unwrap_or(rec.started_at_ms);
        let request = PatchTaskRequest::finish(title, format_utc(end_ms));
        return match client.patch_task(child_id, &request).await {
            Ok(()) => {
                rec.finish_state = FinishState::Done;
                rec.finish_error = None;
                rec.attempts = rec.attempts.saturating_add(1);
                save_segment(state, &rec);
                if state.reviews_in_flight.remove(&rec.segment_id) {
                    let _ = state.with_journal(|j| j.mark_review_done(rec.segment_id));
                    state.emit(WorkerEvent::ReviewSettled {
                        segment_id: rec.segment_id,
                        ok: true,
                        duplicate: false,
                        error: None,
                    });
                }
                StepOutcome::Progressed
            }
            Err(err) => {
                rec.attempts = rec.attempts.saturating_add(1);
                rec.finish_error = Some(err.to_string());
                save_segment(state, &rec);
                StepOutcome::Retry
            }
        };
    }
    StepOutcome::Progressed
}

async fn settle_review(
    state: &mut WorkerState,
    segment_id: Uuid,
    decision: ReviewDecision,
    decision_version: u32,
    ended_at_ms: i64,
    elapsed_ms: u64,
    title: String,
    continue_after: bool,
    click_ms: Option<i64>,
) {
    // Read the remote child first. A successful read proves whether it was
    // modified; an offline read failure still allows local settlement.
    if let Some(client) = state.client.clone() {
        let child_id = state.with_journal(|j| {
            j.get_segment(segment_id)
                .ok()
                .flatten()
                .and_then(|s| s.child_task_id)
        });
        if let Some(child_id) = child_id {
            if let Ok(task) = client.get_task(child_id).await {
                let remote_end = parse_task_time(task.end_date.as_deref());
                if task.done || remote_end.is_some() {
                    let message = format!(
                        "子任务 #{child_id} 已被修改（完成状态：{}，结束时间：{}）。",
                        if task.done { "已完成" } else { "未完成" },
                        remote_end
                            .map(local_datetime)
                            .unwrap_or_else(|| "未设置".into())
                    );
                    let _ = state
                        .with_journal(|j| j.mark_review_conflict(segment_id, message.clone()));
                    state.emit(WorkerEvent::ReviewConflict { message });
                    state.emit_final_status();
                    return;
                }
            }
        }
    }
    let applied = state
        .with_journal(|j| {
            j.settle_review(
                segment_id,
                decision,
                decision_version,
                ended_at_ms,
                elapsed_ms,
                title,
                continue_after,
                click_ms,
            )
        })
        .unwrap_or(false);
    if !applied {
        state.emit(WorkerEvent::ReviewSettled {
            segment_id,
            ok: true,
            duplicate: true,
            error: None,
        });
        return;
    }
    drain(state).await;
    let rec = state.with_journal(|j| j.get_segment(segment_id).ok().flatten());
    let settled = rec
        .as_ref()
        .map(|r| r.finish_state == FinishState::Done)
        .unwrap_or(false);
    if settled {
        let _ = state.with_journal(|j| j.mark_review_done(segment_id));
        state.emit(WorkerEvent::ReviewSettled {
            segment_id,
            ok: true,
            duplicate: false,
            error: None,
        });
    } else {
        let error = rec
            .as_ref()
            .and_then(|r| r.finish_error.clone())
            .unwrap_or_else(|| "网络不可用，已保存本地结算".into());
        state.reviews_in_flight.insert(segment_id);
        state.emit(WorkerEvent::ReviewSettled {
            segment_id,
            ok: false,
            duplicate: false,
            error: Some(error),
        });
    }
}

async fn reconcile_remote_create(
    client: &ApiClient,
    segment_id: Uuid,
    owner: &str,
) -> ReconcileResult {
    match client.get_tasks().await {
        Ok(tasks) => reconcile_create_match(&tasks, segment_id, owner),
        Err(err) => ReconcileResult::CheckFailed(err),
    }
}

async fn recheck_create(state: &mut WorkerState, segment_id: Uuid) {
    let Some(client) = state.client.clone() else {
        state.emit(WorkerEvent::CreateUncertain {
            segment_id,
            checked_not_found: false,
            error: Some("尚未连接 Vikunja，无法重新检查。".into()),
        });
        return;
    };
    let rec = state.with_journal(|j| j.get_segment(segment_id).ok().flatten());
    let Some(mut rec) = rec else { return };
    if rec.create_state != StepState::Uncertain {
        return;
    }
    match reconcile_remote_create(&client, segment_id, &rec.owner_id).await {
        ReconcileResult::Found(id) => {
            rec.child_task_id = Some(id);
            rec.create_state = StepState::Done;
            rec.create_error = None;
            save_segment(state, &rec);
            state.recheck_ok.remove(&segment_id);
            drain(state).await;
        }
        ReconcileResult::NotFound => {
            rec.create_error = None;
            save_segment(state, &rec);
            state.recheck_ok.insert(segment_id);
            state.emit(WorkerEvent::CreateUncertain {
                segment_id,
                checked_not_found: true,
                error: Some("已重新检查服务器，未找到该子任务。可以确认重新创建。".into()),
            });
        }
        ReconcileResult::Multiple => {
            state.recheck_ok.remove(&segment_id);
            state.emit(WorkerEvent::CreateUncertain {
                segment_id,
                checked_not_found: false,
                error: Some("找到多条匹配记录，请先在 Vikunja 中检查并处理。".into()),
            });
        }
        ReconcileResult::CheckFailed(err) => {
            state.recheck_ok.remove(&segment_id);
            state.emit(WorkerEvent::CreateUncertain {
                segment_id,
                checked_not_found: false,
                error: Some(format!("重新检查失败：{}", err.short_message())),
            });
        }
    }
}

async fn check_active(
    state: &WorkerState,
    request_id: u64,
    purpose: CheckPurpose,
    local_active_session: Option<Uuid>,
) {
    let Some(client) = state.client.clone() else {
        state.emit(WorkerEvent::ActiveCheckResult {
            request_id,
            purpose,
            local_active_session,
            open_records: Vec::new(),
            error: Some(ApiError::Network {
                message: "尚未连接 Vikunja".into(),
            }),
        });
        return;
    };
    let owner = state
        .conn
        .as_ref()
        .map(|c| c.owner_id.clone())
        .unwrap_or_default();
    match client.get_tasks().await {
        Err(err) => {
            state.emit(WorkerEvent::ActiveCheckResult {
                request_id,
                purpose,
                local_active_session,
                open_records: Vec::new(),
                error: Some(err),
            });
        }
        Ok(tasks) => {
            let accounted: HashSet<Uuid> = state.with_journal(|j| {
                j.list_segments()
                    .map(|list| list.into_iter().map(|s| s.segment_id).collect())
                    .unwrap_or_default()
            });
            let open_records =
                find_open_records(&tasks, &owner, &accounted, local_active_session);
            state.emit(WorkerEvent::ActiveCheckResult {
                request_id,
                purpose,
                local_active_session,
                open_records,
                error: None,
            });
        }
    }
}

async fn resolve_active(state: &mut WorkerState, request_id: u64, close: Vec<CloseDecision>) {
    let Some(client) = state.client.clone() else {
        state.emit(WorkerEvent::ResolveResult {
            request_id,
            failed: vec!["尚未连接 Vikunja，无法结束遗留记录。".into()],
        });
        return;
    };
    let mut failed = Vec::new();
    for decision in close {
        let elapsed = (decision.ended_at_ms - decision.started_at_ms).max(0) as u64;
        let parent_title = match decision.parent_title.as_deref() {
            Some(title) if !title.trim().is_empty() => Some(title.to_string()),
            _ => match decision.parent_id {
                Some(parent_id) => client.get_task(parent_id).await.ok().map(|t| t.title),
                None => None,
            },
        };
        let title = segment_title(
            parent_title.as_deref().unwrap_or(""),
            decision.started_at_ms,
            Some(decision.ended_at_ms),
            elapsed,
        );
        let request = PatchTaskRequest::finish(title.clone(), format_utc(decision.ended_at_ms));
        let result = client.patch_task(decision.child_task_id, &request).await;
        let error_text = result.as_ref().err().map(|e| e.to_string());
        if let Some(err) = &error_text {
            if let Some(api_err) = result.as_ref().err() {
                failed.push(format!("#{}：{}", decision.child_task_id, api_err.short_message()));
            } else {
                let _ = err;
            }
        }
        if let Some(session_id) = decision.session_id {
            state.with_journal(|j| {
                let Ok(Some(mut rec)) = j.get_segment(session_id) else {
                    return;
                };
                rec.child_task_id.get_or_insert(decision.child_task_id);
                rec.ended_at_ms = Some(decision.ended_at_ms);
                rec.elapsed_ms = Some(elapsed);
                rec.finish_title = Some(title);
                if result.is_ok() {
                    rec.finish_state = FinishState::Done;
                    rec.finish_error = None;
                } else if rec.finish_state != FinishState::Done {
                    rec.finish_state = FinishState::Pending;
                    rec.finish_error = error_text.clone();
                }
                let _ = j.update_segment(&rec);
            });
        }
    }
    state.emit(WorkerEvent::ResolveResult { request_id, failed });
    state.emit_final_status();
    if state.summary().map(|s| s.pending > 0).unwrap_or(false) {
        drain(state).await;
    }
}

async fn refresh_catalog(state: &WorkerState, request_id: u64) {
    let Some(client) = state.client.clone() else {
        state.emit(WorkerEvent::CatalogError {
            request_id,
            message: "尚未连接 Vikunja，请先在设置中完成配置。".into(),
        });
        return;
    };

    // Projects: fetch all pages, then publish once.
    let mut projects: Vec<Project> = Vec::new();
    let mut page: u32 = 1;
    loop {
        match client.fetch_projects_page(page, 50).await {
            Ok(fetched) => {
                let count = fetched.items.len();
                projects.extend(fetched.items);
                let done = match fetched.total_pages {
                    Some(tp) => page >= tp || count == 0,
                    None => count < 50,
                };
                if done || page >= 200 {
                    break;
                }
                page += 1;
            }
            Err(err) => {
                state.emit(WorkerEvent::CatalogError {
                    request_id,
                    message: err.to_string(),
                });
                return;
            }
        }
    }
    let mut seen_projects = HashSet::new();
    projects.retain(|p| seen_projects.insert(p.id));
    state.emit(WorkerEvent::CatalogProjects {
        request_id,
        projects: projects.clone(),
    });

    // Tasks: publish page by page so the picker can update in the background.
    let mut tasks: Vec<Task> = Vec::new();
    let mut page: u32 = 1;
    loop {
        match client.fetch_tasks_page(page, 50).await {
            Ok(fetched) => {
                let count = fetched.items.len();
                let total_pages = fetched.total_pages;
                let page_tasks = fetched.items;
                let done = match total_pages {
                    Some(tp) => page >= tp || count == 0,
                    None => count < 50,
                };
                state.emit(WorkerEvent::CatalogTasksPage {
                    request_id,
                    page,
                    total_pages,
                    tasks: page_tasks.clone(),
                    done,
                });
                tasks.extend(page_tasks);
                if done || page >= 1000 {
                    break;
                }
                page += 1;
            }
            Err(err) => {
                state.emit(WorkerEvent::CatalogError {
                    request_id,
                    message: err.to_string(),
                });
                return;
            }
        }
    }
    let mut seen_tasks = HashSet::new();
    tasks.retain(|t| seen_tasks.insert(t.id));
    if let Err(err) = state.with_journal(|j| j.save_catalog_cache(&projects, &tasks)) {
        log::warn!("failed to persist catalog cache: {err}");
    }
    state.emit(WorkerEvent::CatalogDone { request_id });
}
