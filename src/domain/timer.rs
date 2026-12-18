//! Pure timer state machine.
//!
//! The machine never reads the system clock itself: callers pass a [`Now`]
//! value and receive [`TimerEffect`]s describing which remote operations must
//! be persisted and synchronized.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Reference to the parent Vikunja task the user is tracking time against.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRef {
    pub id: i64,
    pub project_id: i64,
    pub title: String,
    #[serde(default)]
    pub project_title: String,
    #[serde(default)]
    pub project_path: String,
    #[serde(default)]
    pub identifier: Option<String>,
    #[serde(default)]
    pub project_color: Option<String>,
}

impl TaskRef {
    /// Short identifier shown in the picker (`#123` or the project identifier).
    pub fn display_id(&self) -> String {
        self.identifier
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("#{}", self.id))
    }

    /// Full project path for the tooltip.
    pub fn full_project_path(&self) -> String {
        if self.project_path.trim().is_empty() {
            self.project_title.clone()
        } else {
            self.project_path.clone()
        }
    }
}

/// A pair of clock readings. `mono_ms` comes from a monotonic clock
/// (`std::time::Instant`), `wall_ms` from the system UTC clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    pub wall_ms: i64,
    pub mono_ms: u64,
}

/// The public action set from the design document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Select(i64),
    Play,
    Pause,
    Stop,
    Retry,
    Quit,
}

/// Synchronization state shown in the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncState {
    Clean,
    Sending,
    Pending,
    Conflict,
}

/// Why the running segment was frozen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwayReason {
    Idle,
    Locked,
    Suspended,
}

impl AwayReason {
    pub fn as_str(self) -> &'static str {
        match self {
            AwayReason::Idle => "idle",
            AwayReason::Locked => "locked",
            AwayReason::Suspended => "suspended",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "locked" => AwayReason::Locked,
            "suspended" => AwayReason::Suspended,
            _ => AwayReason::Idle,
        }
    }
}

/// User decision for a pending absence interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    /// Count the interval as work on the original task.
    Include,
    /// Do not count the interval; the rest stays local only.
    Rest,
}

impl ReviewDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewDecision::Include => "include",
            ReviewDecision::Rest => "rest",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "include" => Some(ReviewDecision::Include),
            "rest" => Some(ReviewDecision::Rest),
            _ => None,
        }
    }
}

/// Timer state as described in the design document.
///
/// `Away` and `Review` freeze the round at the moment the user left. The
/// remote child task stays open until the user decides what to do with the
/// interval, so no `FinishSegment` is emitted when entering either state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimerState {
    Idle {
        selected: Option<i64>,
    },
    Running {
        parent: i64,
        segment: Uuid,
        prior_ms: u64,
    },
    Away {
        parent: i64,
        segment: Uuid,
        /// Round time accumulated by earlier segments.
        prior_ms: u64,
        /// Current segment elapsed at `away_start_ms`.
        frozen_ms: u64,
        away_start_ms: i64,
        reason: AwayReason,
    },
    Review {
        parent: i64,
        segment: Uuid,
        prior_ms: u64,
        frozen_ms: u64,
        away_start_ms: i64,
        returned_at_ms: i64,
        reason: AwayReason,
    },
    Paused {
        parent: i64,
        elapsed_ms: u64,
    },
}

/// Details of the currently open segment. Persisted in the timer snapshot so
/// the round can be resumed after a restart ("keep timing and exit").
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActiveSegment {
    pub segment_id: Uuid,
    pub parent_id: i64,
    /// Wall-clock start of the segment; used for the remote `start_date` and title.
    pub started_wall_ms: i64,
    /// Wall-clock start of the current monotonic chunk. Normally identical to
    /// `started_wall_ms`; moved forward when a sleep gap is folded into `prior_ms`.
    pub chunk_started_wall_ms: i64,
    /// Monotonic timestamp matching `chunk_started_wall_ms`.
    pub chunk_started_mono_ms: u64,
    /// Elapsed time in this segment before the current chunk (sleep adjustment).
    #[serde(default)]
    pub prior_ms: u64,
    #[serde(default)]
    pub rollback_reported: bool,
    /// Child task id when this segment was adopted from a remote open record.
    #[serde(default)]
    pub child_task_id: Option<i64>,
}

impl ActiveSegment {
    fn chunk_elapsed_ms(&self, now: Now) -> u64 {
        now.mono_ms.saturating_sub(self.chunk_started_mono_ms)
    }

    /// Segment elapsed at a wall-clock instant. Used to freeze the segment at
    /// the last input time when entering `Away`.
    pub fn elapsed_at_wall_ms(&self, wall_ms: i64) -> u64 {
        if wall_ms <= self.chunk_started_wall_ms {
            return self.prior_ms;
        }
        self.prior_ms
            .saturating_add((wall_ms - self.chunk_started_wall_ms) as u64)
    }

    /// Total elapsed time of this segment.
    pub fn elapsed_ms(&self, now: Now) -> u64 {
        self.prior_ms.saturating_add(self.chunk_elapsed_ms(now))
    }
}

/// Snapshot of a pending absence interval shown by the review card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewInfo {
    pub parent: i64,
    pub segment: Uuid,
    pub round_prior_ms: u64,
    pub frozen_ms: u64,
    pub away_start_ms: i64,
    pub returned_at_ms: Option<i64>,
    pub reason: AwayReason,
}

/// Persistent snapshot of the timer machine.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TimerSnapshot {
    pub state: Option<TimerState>,
    pub parent: Option<TaskRef>,
    pub active: Option<ActiveSegment>,
    #[serde(default)]
    pub paused_elapsed_ms: u64,
}

/// Remote actions produced by a state transition. The caller persists the
/// intent before handing it to the sync worker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimerEffect {
    StartSegment {
        segment_id: Uuid,
        parent: TaskRef,
        started_at_ms: i64,
        /// Time already accumulated in this round before the new segment.
        round_prior_ms: u64,
    },
    FinishSegment {
        segment_id: Uuid,
        parent: TaskRef,
        started_at_ms: i64,
        ended_at_ms: i64,
        elapsed_ms: u64,
    },
}

/// Notices about wall-clock anomalies detected by [`Timer::tick`] or transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockNotice {
    /// The system slept (or the process was suspended): `added_ms` was added
    /// to the round and the segment continues.
    ClockAdjusted { added_ms: u64 },
    /// The wall clock jumped backwards relative to the monotonic clock.
    ClockRollback { skew_ms: i64 },
}

/// Result of dispatching one action.
#[derive(Clone, Debug, Default)]
pub struct Step {
    pub effects: Vec<TimerEffect>,
    /// True when Play was pressed without a task selection and the picker
    /// should be opened instead.
    pub open_picker: bool,
    pub notices: Vec<ClockNotice>,
}

/// If the wall clock is ahead of the monotonic clock by more than this, assume
/// the machine was suspended/slept and fold the gap into elapsed time.
const SLEEP_THRESHOLD_MS: i64 = 2_000;
/// A backwards jump larger than this triggers a clock-rollback notice.
const ROLLBACK_THRESHOLD_MS: i64 = 1_000;

#[derive(Clone, Debug)]
pub struct Timer {
    state: TimerState,
    parent: Option<TaskRef>,
    active: Option<ActiveSegment>,
    paused_elapsed_ms: u64,
}

impl Default for Timer {
    fn default() -> Self {
        Self {
            state: TimerState::Idle { selected: None },
            parent: None,
            active: None,
            paused_elapsed_ms: 0,
        }
    }
}

impl Timer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> &TimerState {
        &self.state
    }

    pub fn parent(&self) -> Option<&TaskRef> {
        self.parent.as_ref()
    }

    pub fn active(&self) -> Option<&ActiveSegment> {
        self.active.as_ref()
    }

    pub fn paused_elapsed_ms(&self) -> u64 {
        self.paused_elapsed_ms
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, TimerState::Running { .. })
    }

    pub fn is_away(&self) -> bool {
        matches!(self.state, TimerState::Away { .. })
    }

    pub fn is_review(&self) -> bool {
        matches!(self.state, TimerState::Review { .. })
    }

    /// True while the round is frozen waiting for an idle decision.
    pub fn is_away_or_review(&self) -> bool {
        self.is_away() || self.is_review()
    }

    pub fn is_paused(&self) -> bool {
        matches!(self.state, TimerState::Paused { .. })
    }

    pub fn is_idle(&self) -> bool {
        matches!(self.state, TimerState::Idle { .. })
    }

    /// Currently selected or tracked parent task id.
    pub fn selected_id(&self) -> Option<i64> {
        match &self.state {
            TimerState::Idle { selected } => *selected,
            TimerState::Running { parent, .. }
            | TimerState::Away { parent, .. }
            | TimerState::Review { parent, .. }
            | TimerState::Paused { parent, .. } => Some(*parent),
        }
    }

    /// The segment UUID of the currently running segment, if any.
    pub fn active_segment_id(&self) -> Option<Uuid> {
        self.active.as_ref().map(|a| a.segment_id)
    }

    /// Current segment elapsed time (not the round total).
    pub fn current_segment_elapsed_ms(&self, now: Now) -> u64 {
        match &self.state {
            TimerState::Away { frozen_ms, .. } | TimerState::Review { frozen_ms, .. } => {
                *frozen_ms
            }
            _ => self
                .active
                .as_ref()
                .map(|a| a.elapsed_ms(now))
                .unwrap_or(0),
        }
    }

    /// Cumulative time of the current round:
    /// finished segments of this round + current segment.
    pub fn elapsed_ms(&self, now: Now) -> u64 {
        match &self.state {
            TimerState::Idle { .. } => 0,
            TimerState::Paused { elapsed_ms, .. } => *elapsed_ms,
            TimerState::Running { prior_ms, .. } => {
                prior_ms.saturating_add(self.current_segment_elapsed_ms(now))
            }
            TimerState::Away {
                prior_ms, frozen_ms, ..
            }
            | TimerState::Review {
                prior_ms, frozen_ms, ..
            } => prior_ms.saturating_add(*frozen_ms),
        }
    }

    /// Frozen round time while away/reviewing, or `None` while not frozen.
    pub fn frozen_round_ms(&self) -> Option<u64> {
        match &self.state {
            TimerState::Away {
                prior_ms, frozen_ms, ..
            }
            | TimerState::Review {
                prior_ms, frozen_ms, ..
            } => Some(prior_ms.saturating_add(*frozen_ms)),
            _ => None,
        }
    }

    /// Pending review interval, if any.
    pub fn review(&self) -> Option<ReviewInfo> {
        match &self.state {
            TimerState::Away {
                parent,
                segment,
                prior_ms,
                frozen_ms,
                away_start_ms,
                reason,
                ..
            } => Some(ReviewInfo {
                parent: *parent,
                segment: *segment,
                round_prior_ms: *prior_ms,
                frozen_ms: *frozen_ms,
                away_start_ms: *away_start_ms,
                returned_at_ms: None,
                reason: *reason,
            }),
            TimerState::Review {
                parent,
                segment,
                prior_ms,
                frozen_ms,
                away_start_ms,
                returned_at_ms,
                reason,
            } => Some(ReviewInfo {
                parent: *parent,
                segment: *segment,
                round_prior_ms: *prior_ms,
                frozen_ms: *frozen_ms,
                away_start_ms: *away_start_ms,
                returned_at_ms: Some(*returned_at_ms),
                reason: *reason,
            }),
            _ => None,
        }
    }

    /// Freeze the running round because the user left.
    ///
    /// `away_start_ms` is the last input time (or the segment start when the
    /// last input predates it). The segment stays open remotely.
    pub fn enter_away(
        &mut self,
        now: Now,
        away_start_ms: i64,
        reason: AwayReason,
    ) -> bool {
        let TimerState::Running {
            parent,
            segment,
            prior_ms,
        } = self.state.clone()
        else {
            return false;
        };
        let Some(active) = self.active.as_ref() else {
            return false;
        };
        let away_start_ms = away_start_ms.max(active.started_wall_ms);
        let frozen_ms = active.elapsed_at_wall_ms(away_start_ms);
        self.state = TimerState::Away {
            parent,
            segment,
            prior_ms,
            frozen_ms,
            away_start_ms,
            reason,
        };
        let _ = now;
        true
    }

    /// Keep the earlier away start when a lock/suspend event arrives while the
    /// user is already away. The frozen segment time is recomputed for the
    /// earlier instant.
    pub fn merge_away_start(&mut self, event_ms: i64) -> bool {
        let TimerState::Away { away_start_ms, .. } = &self.state else {
            return false;
        };
        if event_ms >= *away_start_ms {
            return false;
        }
        let frozen = self
            .active
            .as_ref()
            .map(|a| a.elapsed_at_wall_ms(event_ms))
            .unwrap_or(0);
        if let TimerState::Away {
            away_start_ms,
            frozen_ms,
            ..
        } = &mut self.state
        {
            *away_start_ms = event_ms;
            *frozen_ms = frozen;
        }
        true
    }

    /// The user returned: fix the end of the pending interval.
    pub fn enter_review(&mut self, returned_at_ms: i64) -> bool {
        let TimerState::Away {
            parent,
            segment,
            prior_ms,
            frozen_ms,
            away_start_ms,
            reason,
        } = self.state.clone()
        else {
            return false;
        };
        let returned_at_ms = returned_at_ms.max(away_start_ms);
        self.state = TimerState::Review {
            parent,
            segment,
            prior_ms,
            frozen_ms,
            away_start_ms,
            returned_at_ms,
            reason,
        };
        true
    }

    /// Resolve the pending interval. Emits the finish effect for the open
    /// segment with the fixed end time. The round ends paused; a following
    /// continue is started by [`Timer::continue_round_at`] once the previous
    /// segment has settled remotely.
    pub fn resolve_review(
        &mut self,
        decision: ReviewDecision,
        now: Now,
    ) -> Option<(TimerEffect, u64)> {
        let TimerState::Review {
            parent,
            segment,
            prior_ms,
            frozen_ms,
            away_start_ms,
            returned_at_ms,
            ..
        } = self.state.clone()
        else {
            return None;
        };
        let (ended_at_ms, segment_elapsed) = match decision {
            ReviewDecision::Include => {
                let extra = (returned_at_ms.saturating_sub(away_start_ms)).max(0) as u64;
                (returned_at_ms, frozen_ms.saturating_add(extra))
            }
            ReviewDecision::Rest => (away_start_ms, frozen_ms),
        };
        if self.active.as_ref().map(|a| a.segment_id) != Some(segment) {
            return None;
        }
        let effect = self.finish_active_at(ended_at_ms, segment_elapsed, now);
        let total = prior_ms.saturating_add(segment_elapsed);
        self.state = TimerState::Paused {
            parent,
            elapsed_ms: total,
        };
        self.paused_elapsed_ms = total;
        Some((effect, total))
    }

    /// Start a new segment after a resolved review. The segment begins at
    /// `click_ms` (the moment the user confirmed), so the wait for the previous
    /// settlement counts once the segment exists.
    pub fn continue_round_at(&mut self, click_ms: i64, now: Now) -> Option<TimerEffect> {
        let TimerState::Paused {
            parent, elapsed_ms, ..
        } = self.state.clone()
        else {
            return None;
        };
        let meta = self.parent.clone().filter(|p| p.id == parent)?;
        let mut effect = self.start_segment(meta, elapsed_ms, now, None);
        if let Some(active) = self.active.as_mut() {
            active.started_wall_ms = click_ms;
            active.chunk_started_wall_ms = now.wall_ms;
            active.chunk_started_mono_ms = now.mono_ms;
            active.prior_ms = now.wall_ms.saturating_sub(click_ms).max(0) as u64;
            if let TimerEffect::StartSegment {
                started_at_ms, ..
            } = &mut effect
            {
                *started_at_ms = click_ms;
            }
        }
        Some(effect)
    }

    fn start_segment(
        &mut self,
        parent: TaskRef,
        round_prior_ms: u64,
        now: Now,
        child_task_id: Option<i64>,
    ) -> TimerEffect {
        let segment_id = Uuid::new_v4();
        let parent_id = parent.id;
        let started_wall_ms = now.wall_ms;
        self.active = Some(ActiveSegment {
            segment_id,
            parent_id,
            started_wall_ms,
            chunk_started_wall_ms: now.wall_ms,
            chunk_started_mono_ms: now.mono_ms,
            prior_ms: 0,
            rollback_reported: false,
            child_task_id,
        });
        self.state = TimerState::Running {
            parent: parent_id,
            segment: segment_id,
            prior_ms: round_prior_ms,
        };
        self.paused_elapsed_ms = 0;
        self.parent = Some(parent.clone());
        TimerEffect::StartSegment {
            segment_id,
            parent,
            started_at_ms: started_wall_ms,
            round_prior_ms,
        }
    }

    /// Finish the open segment at an explicit end time with an explicit
    /// elapsed duration. Used by the idle review decisions.
    fn finish_active_at(&mut self, ended_at_ms: i64, elapsed_ms: u64, _now: Now) -> TimerEffect {
        let active = self.active.take().expect("active segment");
        let parent = self.parent.clone().unwrap_or_else(|| TaskRef {
            id: active.parent_id,
            project_id: 0,
            title: String::new(),
            project_title: String::new(),
            project_path: String::new(),
            identifier: None,
            project_color: None,
        });
        TimerEffect::FinishSegment {
            segment_id: active.segment_id,
            parent,
            started_at_ms: active.started_wall_ms,
            ended_at_ms: ended_at_ms.max(active.started_wall_ms),
            elapsed_ms,
        }
    }

    fn reconcile_sleep(&mut self, now: Now, notices: &mut Vec<ClockNotice>) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let wall_delta = now.wall_ms.saturating_sub(active.chunk_started_wall_ms);
        let mono_delta = now.mono_ms.saturating_sub(active.chunk_started_mono_ms) as i64;
        if wall_delta < -ROLLBACK_THRESHOLD_MS && mono_delta >= 0 {
            if !active.rollback_reported {
                active.rollback_reported = true;
                notices.push(ClockNotice::ClockRollback {
                    skew_ms: -wall_delta,
                });
            }
            return;
        }
        if wall_delta > mono_delta + SLEEP_THRESHOLD_MS && wall_delta > 0 {
            let added = wall_delta as u64;
            active.prior_ms = active.prior_ms.saturating_add(added);
            active.chunk_started_wall_ms = now.wall_ms;
            active.chunk_started_mono_ms = now.mono_ms;
            notices.push(ClockNotice::ClockAdjusted { added_ms: added });
        } else if active.rollback_reported
            && wall_delta >= 0
            && (wall_delta - mono_delta).abs() <= SLEEP_THRESHOLD_MS
        {
            active.rollback_reported = false;
        }
    }

    /// Called once per second while running. Handles sleep gaps and wall-clock
    /// rollback notifications without changing the user's selection.
    pub fn tick(&mut self, now: Now) -> Option<ClockNotice> {
        if !self.is_running() || self.active.is_none() {
            return None;
        }
        let mut notices = Vec::new();
        self.reconcile_sleep(now, &mut notices);
        notices.into_iter().next()
    }

    fn finish_active(&mut self, now: Now, notices: &mut Vec<ClockNotice>) -> Option<(TimerEffect, u64)> {
        self.reconcile_sleep(now, notices);
        let active = self.active.take()?;
        let parent = self
            .parent
            .clone()
            .unwrap_or_else(|| TaskRef {
                id: active.parent_id,
                project_id: 0,
                title: String::new(),
                project_title: String::new(),
                project_path: String::new(),
                identifier: None,
                project_color: None,
            });
        let chunk_elapsed = active.chunk_elapsed_ms(now);
        let elapsed_ms = active.prior_ms.saturating_add(chunk_elapsed);
        // Never let the end timestamp precede the start when the wall clock
        // jumped backwards; base the end on the monotonic elapsed time instead.
        let computed_end = active
            .chunk_started_wall_ms
            .saturating_add(i64::try_from(chunk_elapsed).unwrap_or(i64::MAX));
        let ended_at_ms = now.wall_ms.max(computed_end);
        let effect = TimerEffect::FinishSegment {
            segment_id: active.segment_id,
            parent,
            started_at_ms: active.started_wall_ms,
            ended_at_ms,
            elapsed_ms,
        };
        Some((effect, elapsed_ms))
    }

    fn parent_matches(&self, id: i64) -> Option<TaskRef> {
        self.parent.as_ref().filter(|p| p.id == id).cloned()
    }

    /// Dispatch an action. `task` supplies metadata for `Action::Select`.
    pub fn handle(&mut self, action: Action, now: Now, task: Option<TaskRef>) -> Step {
        let mut step = Step::default();
        match action {
            Action::Select(id) => {
                let meta = task
                    .filter(|t| t.id == id)
                    .or_else(|| self.parent_matches(id));
                match self.state.clone() {
                    TimerState::Idle { .. } => {
                        // Preselect only; never starts timing.
                        if let Some(meta) = meta {
                            self.state = TimerState::Idle {
                                selected: Some(id),
                            };
                            self.parent = Some(meta);
                            self.paused_elapsed_ms = 0;
                        }
                    }
                    TimerState::Running { parent, .. } => {
                        if parent == id {
                            // Selecting the current task only closes the picker.
                            return step;
                        }
                        let Some(meta) = meta else {
                            return step;
                        };
                        let mut notices = Vec::new();
                        if let Some((finish, _)) = self.finish_active(now, &mut notices) {
                            step.effects.push(finish);
                        }
                        let start = self.start_segment(meta, 0, now, None);
                        step.effects.push(start);
                        step.notices = notices;
                    }
                    TimerState::Paused { parent, .. } => {
                        if parent == id {
                            return step;
                        }
                        // Changing selection while paused ends the old round
                        // locally; the new task waits for Play.
                        if let Some(meta) = meta {
                            self.state = TimerState::Idle {
                                selected: Some(id),
                            };
                            self.parent = Some(meta);
                            self.paused_elapsed_ms = 0;
                            self.active = None;
                        }
                    }
                    // A pending absence must be resolved first; the caller
                    // reopens the review card instead of switching tasks.
                    TimerState::Away { .. } | TimerState::Review { .. } => {}
                }
            }
            Action::Play => match self.state.clone() {
                TimerState::Running { .. } => {}
                TimerState::Idle { selected } => {
                    let parent = selected.and_then(|id| {
                        task.filter(|t| t.id == id)
                            .or_else(|| self.parent_matches(id))
                    });
                    match parent {
                        Some(parent) => {
                            let start = self.start_segment(parent, 0, now, None);
                            step.effects.push(start);
                        }
                        None => step.open_picker = true,
                    }
                }
                TimerState::Paused {
                    parent,
                    elapsed_ms,
                } => {
                    let meta = task
                        .filter(|t| t.id == parent)
                        .or_else(|| self.parent_matches(parent));
                    match meta {
                        Some(meta) => {
                            let start = self.start_segment(meta, elapsed_ms, now, None);
                            step.effects.push(start);
                        }
                        None => step.open_picker = true,
                    }
                }
                // Pending absence: the caller opens the review card.
                TimerState::Away { .. } | TimerState::Review { .. } => {}
            },
            Action::Pause => {
                if let TimerState::Running { parent, .. } = self.state.clone() {
                    if let Some((finish, segment_elapsed)) =
                        self.finish_active(now, &mut step.notices)
                    {
                        let prior = match &self.state {
                            TimerState::Running { prior_ms, .. } => *prior_ms,
                            _ => 0,
                        };
                        let total = prior.saturating_add(segment_elapsed);
                        self.state = TimerState::Paused {
                            parent,
                            elapsed_ms: total,
                        };
                        self.paused_elapsed_ms = total;
                        self.active = None;
                        step.effects.push(finish);
                    }
                }
            }
            Action::Stop => match self.state.clone() {
                TimerState::Running { parent, .. } => {
                    if let Some((finish, _)) = self.finish_active(now, &mut step.notices) {
                        step.effects.push(finish);
                    }
                    self.state = TimerState::Idle {
                        selected: Some(parent),
                    };
                    self.paused_elapsed_ms = 0;
                }
                TimerState::Paused { parent, .. } => {
                    // No remote write: the segment was already completed on pause.
                    self.state = TimerState::Idle {
                        selected: Some(parent),
                    };
                    self.paused_elapsed_ms = 0;
                }
                // Pending absence must be resolved before the round can end.
                TimerState::Away { .. } | TimerState::Review { .. } => {}
                TimerState::Idle { .. } => {}
            },
            Action::Retry | Action::Quit => {}
        }
        step
    }

    /// Adopt a remote open record as the currently running segment.
    pub fn adopt_running(
        &mut self,
        task: TaskRef,
        segment_id: Uuid,
        started_wall_ms: i64,
        child_task_id: Option<i64>,
        now: Now,
    ) {
        let elapsed_before_chunk = now.wall_ms.saturating_sub(started_wall_ms).max(0) as u64;
        let parent_id = task.id;
        self.parent = Some(task);
        self.active = Some(ActiveSegment {
            segment_id,
            parent_id,
            started_wall_ms,
            chunk_started_wall_ms: now.wall_ms,
            chunk_started_mono_ms: now.mono_ms,
            prior_ms: elapsed_before_chunk,
            rollback_reported: false,
            child_task_id,
        });
        self.paused_elapsed_ms = 0;
        self.state = TimerState::Running {
            parent: parent_id,
            segment: segment_id,
            prior_ms: 0,
        };
    }

    /// Reset the local timer to Idle while keeping the selected parent.
    pub fn reset_to_idle(&mut self) {
        let selected = self.selected_id();
        self.state = TimerState::Idle { selected };
        self.active = None;
        self.paused_elapsed_ms = 0;
    }

    pub fn snapshot(&self) -> TimerSnapshot {
        TimerSnapshot {
            state: Some(self.state.clone()),
            parent: self.parent.clone(),
            active: self.active.clone(),
            paused_elapsed_ms: self.paused_elapsed_ms,
        }
    }

    /// Restore a timer from a persisted snapshot. A running segment resumes
    /// from its original start time (downtime is counted). A frozen Away or
    /// Review interval is restored as-is: the pending time must never be
    /// extended by "now".
    pub fn from_snapshot(snapshot: &TimerSnapshot, now: Now) -> Self {
        let mut timer = Timer {
            state: snapshot.state.clone().unwrap_or(TimerState::Idle { selected: None }),
            parent: snapshot.parent.clone(),
            active: snapshot.active.clone(),
            paused_elapsed_ms: snapshot.paused_elapsed_ms,
        };
        let frozen = timer.is_away_or_review();
        if let Some(active) = timer.active.as_mut() {
            if frozen {
                // Keep the recorded chunk so a later decision can compute the
                // exact fixed end. Only the monotonic clock needs rebasing.
                active.chunk_started_mono_ms = now.mono_ms;
            } else {
                // The previous process's monotonic clock is meaningless here:
                // fold everything since the last persisted chunk into prior_ms
                // and start a fresh monotonic chunk at "now". The original
                // start time is preserved for titles and remote start_date.
                let since_chunk = now.wall_ms.saturating_sub(active.chunk_started_wall_ms);
                if since_chunk > 0 {
                    active.prior_ms = active.prior_ms.saturating_add(since_chunk as u64);
                    active.chunk_started_wall_ms = now.wall_ms;
                } else if since_chunk < 0 {
                    active.rollback_reported = true;
                }
                active.chunk_started_mono_ms = now.mono_ms;
            }
        }
        match &timer.state {
            TimerState::Running { .. } if timer.active.is_none() => {
                let selected = timer.selected_id();
                timer.state = TimerState::Idle { selected };
            }
            TimerState::Paused { elapsed_ms, .. } => {
                timer.paused_elapsed_ms = *elapsed_ms;
                timer.active = None;
            }
            TimerState::Idle { .. } => {
                timer.active = None;
                timer.paused_elapsed_ms = 0;
            }
            _ => {}
        }
        timer
    }
}

/// Format milliseconds as `HH:MM:SS`. Hours grow beyond 99 without wrapping.
pub fn format_hms(ms: u64) -> String {
    let total_seconds = ms / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

/// Format milliseconds as `HH:MM`, truncating to whole minutes. Hours grow
/// beyond 99 without wrapping.
pub fn format_hm(ms: u64) -> String {
    let total_minutes = ms / 60_000;
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;
    format!("{hours:02}:{minutes:02}")
}

/// Compact bar format that adapts to the elapsed duration:
/// * under 1 hour: `MM:SS`
/// * 1 hour to under 24 hours: `HH:MM`
/// * 24 hours or more: `{days}d:{hours:02}`
///
/// Seconds are always truncated, never rounded.
pub fn format_compact(ms: u64) -> String {
    let total_seconds = ms / 1000;
    let total_minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    let total_hours = total_seconds / 3600;
    if total_seconds < 3600 {
        format!("{total_minutes:02}:{seconds:02}")
    } else if total_hours < 24 {
        let minutes = total_minutes % 60;
        format!("{total_hours:02}:{minutes:02}")
    } else {
        let days = total_hours / 24;
        let hours = total_hours % 24;
        format!("{days}d:{hours:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::session::{SessionMarker, parse_marker};

    fn task(id: i64, project: i64, title: &str) -> TaskRef {
        TaskRef {
            id,
            project_id: project,
            title: title.to_string(),
            project_title: "项目".into(),
            project_path: "项目".into(),
            identifier: None,
            project_color: None,
        }
    }

    fn now(wall_ms: i64, mono_ms: u64) -> Now {
        Now { wall_ms, mono_ms }
    }

    #[test]
    fn idle_select_only_preselects() {
        let mut t = Timer::new();
        let step = t.handle(Action::Select(5), now(1_000, 0), Some(task(5, 1, "A")));
        assert!(step.effects.is_empty());
        assert!(t.is_idle());
        assert_eq!(t.selected_id(), Some(5));
        assert_eq!(t.elapsed_ms(now(10_000, 9_000)), 0);
    }

    #[test]
    fn play_without_selection_opens_picker() {
        let mut t = Timer::new();
        let step = t.handle(Action::Play, now(1_000, 0), None);
        assert!(step.open_picker);
        assert!(step.effects.is_empty());
        assert!(t.is_idle());
    }

    #[test]
    fn full_round_pause_continue_stop_example() {
        let mut t = Timer::new();
        let a = task(1001, 7, "DuckDB 性能优化");
        t.handle(Action::Select(1001), now(0, 0), Some(a.clone()));
        // 09:00 start
        let step = t.handle(Action::Play, now(9 * 3_600_000, 0), Some(a.clone()));
        assert_eq!(step.effects.len(), 1);
        let TimerEffect::StartSegment {
            segment_id: first_segment,
            started_at_ms,
            round_prior_ms,
            ..
        } = step.effects[0].clone()
        else {
            panic!("expected start");
        };
        assert_eq!(started_at_ms, 9 * 3_600_000);
        assert_eq!(round_prior_ms, 0);
        assert!(t.is_running());

        // 09:25 pause -> 25 minutes elapsed
        let pause_at = now(9 * 3_600_000 + 25 * 60_000, 25 * 60_000);
        let step = t.handle(Action::Pause, pause_at, None);
        assert_eq!(step.effects.len(), 1);
        let TimerEffect::FinishSegment {
            segment_id,
            ended_at_ms,
            elapsed_ms,
            ..
        } = step.effects[0].clone()
        else {
            panic!("expected finish");
        };
        assert_eq!(segment_id, first_segment);
        assert_eq!(ended_at_ms, 9 * 3_600_000 + 25 * 60_000);
        assert_eq!(elapsed_ms, 25 * 60_000);
        assert!(t.is_paused());
        assert_eq!(t.elapsed_ms(pause_at), 25 * 60_000);
        assert_eq!(t.state(), &TimerState::Paused { parent: 1001, elapsed_ms: 25 * 60_000 });

        // 09:35 play again -> new segment with prior 25 min
        let resume_at = now(9 * 3_600_000 + 35 * 60_000, 35 * 60_000);
        let step = t.handle(Action::Play, resume_at, None);
        let TimerEffect::StartSegment {
            segment_id: second_segment,
            started_at_ms,
            round_prior_ms,
            ..
        } = step.effects[0].clone()
        else {
            panic!("expected start");
        };
        assert_ne!(first_segment, second_segment);
        assert_eq!(started_at_ms, 9 * 3_600_000 + 35 * 60_000);
        assert_eq!(round_prior_ms, 25 * 60_000);
        // 09:45 stop -> total 35 min, second segment 10 min
        let stop_at = now(9 * 3_600_000 + 45 * 60_000, 45 * 60_000);
        assert_eq!(t.elapsed_ms(stop_at), 35 * 60_000);
        let step = t.handle(Action::Stop, stop_at, None);
        let TimerEffect::FinishSegment {
            elapsed_ms,
            ended_at_ms,
            ..
        } = step.effects[0].clone()
        else {
            panic!("expected finish");
        };
        assert_eq!(elapsed_ms, 10 * 60_000);
        assert_eq!(ended_at_ms, stop_at.wall_ms);
        assert!(t.is_idle());
        assert_eq!(t.selected_id(), Some(1001));
        assert_eq!(t.elapsed_ms(stop_at), 0);
    }

    #[test]
    fn stop_from_paused_has_no_remote_write() {
        let mut t = Timer::new();
        let a = task(1, 1, "A");
        t.handle(Action::Select(1), now(0, 0), Some(a.clone()));
        t.handle(Action::Play, now(1000, 0), Some(a));
        t.handle(Action::Pause, now(6000, 5000), None);
        let step = t.handle(Action::Stop, now(9000, 8000), None);
        assert!(step.effects.is_empty());
        assert!(t.is_idle());
        assert_eq!(t.selected_id(), Some(1));
        assert_eq!(t.elapsed_ms(now(9000, 8000)), 0);
    }

    #[test]
    fn switching_while_running_closes_and_opens_at_same_instant() {
        let mut t = Timer::new();
        let a = task(1, 1, "A");
        let b = task(2, 2, "B");
        t.handle(Action::Select(1), now(0, 0), Some(a.clone()));
        t.handle(Action::Play, now(1_000, 0), Some(a));
        let switch_at = now(61_000, 60_000);
        let step = t.handle(Action::Select(2), switch_at, Some(b.clone()));
        assert_eq!(step.effects.len(), 2);
        let TimerEffect::FinishSegment { ended_at_ms, elapsed_ms, .. } = step.effects[0].clone() else { panic!() };
        let TimerEffect::StartSegment { started_at_ms, round_prior_ms, .. } = step.effects[1].clone() else { panic!() };
        assert_eq!(ended_at_ms, switch_at.wall_ms);
        assert_eq!(started_at_ms, switch_at.wall_ms);
        assert_eq!(elapsed_ms, 60_000);
        assert_eq!(round_prior_ms, 0);
        assert!(t.is_running());
        assert_eq!(t.selected_id(), Some(2));
        assert_eq!(t.elapsed_ms(switch_at), 0);
        assert_eq!(t.parent().unwrap().title, "B");
    }

    #[test]
    fn selecting_current_task_while_running_is_noop() {
        let mut t = Timer::new();
        let a = task(1, 1, "A");
        t.handle(Action::Select(1), now(0, 0), Some(a.clone()));
        t.handle(Action::Play, now(1_000, 0), Some(a.clone()));
        let step = t.handle(Action::Select(1), now(5_000, 4_000), Some(a));
        assert!(step.effects.is_empty());
        assert_eq!(t.elapsed_ms(now(5_000, 4_000)), 4_000);
    }

    #[test]
    fn selecting_other_task_while_paused_ends_round_without_remote_write() {
        let mut t = Timer::new();
        let a = task(1, 1, "A");
        let b = task(2, 1, "B");
        t.handle(Action::Select(1), now(0, 0), Some(a.clone()));
        t.handle(Action::Play, now(1_000, 0), Some(a));
        t.handle(Action::Pause, now(11_000, 10_000), None);
        let step = t.handle(Action::Select(2), now(20_000, 19_000), Some(b));
        assert!(step.effects.is_empty());
        assert!(t.is_idle());
        assert_eq!(t.selected_id(), Some(2));
        assert_eq!(t.parent().unwrap().title, "B");
        assert_eq!(t.elapsed_ms(now(20_000, 19_000)), 0);
    }

    #[test]
    fn sleep_gap_is_counted_and_clock_rollback_is_reported() {
        let mut t = Timer::new();
        let a = task(1, 1, "A");
        t.handle(Action::Select(1), now(0, 0), Some(a.clone()));
        t.handle(Action::Play, now(10_000, 0), Some(a));
        // 5 seconds of monotonic time, 10 minutes of wall time -> slept.
        let notice = t.tick(now(10_000 + 600_000, 5_000));
        assert_eq!(notice, Some(ClockNotice::ClockAdjusted { added_ms: 600_000 - 5_000 + 5_000 }));
        // After adjustment, elapsed = 10 minutes (the wall gap) and keeps counting.
        assert_eq!(t.elapsed_ms(now(10_000 + 600_000, 5_000)), 600_000);
        assert_eq!(t.elapsed_ms(now(10_000 + 601_000, 6_000)), 601_000);
        // Wall clock jumps back 1 hour while monotonic advances 1 second.
        let notice = t.tick(now(10_000 + 601_000 - 3_600_000, 7_000));
        assert_eq!(notice, Some(ClockNotice::ClockRollback { skew_ms: 3_600_000 - 1_000 }));
        // Elapsed keeps using the monotonic clock.
        assert_eq!(t.elapsed_ms(now(10_000 + 601_000 - 3_600_000, 7_000)), 602_000);
    }

    #[test]
    fn finish_after_rollback_never_ends_before_start() {
        let mut t = Timer::new();
        let a = task(1, 1, "A");
        t.handle(Action::Select(1), now(0, 0), Some(a.clone()));
        t.handle(Action::Play, now(3_600_000, 0), Some(a));
        // Wall clock rolled back to 0 while 5 seconds passed monotonically.
        let step = t.handle(Action::Pause, now(0, 5_000), None);
        let TimerEffect::FinishSegment { ended_at_ms, elapsed_ms, .. } = step.effects[0].clone() else { panic!() };
        assert_eq!(elapsed_ms, 5_000);
        assert_eq!(ended_at_ms, 3_600_000 + 5_000);
        assert!(step.notices.iter().any(|n| matches!(n, ClockNotice::ClockRollback { .. })));
    }

    #[test]
    fn snapshot_resume_counts_downtime_and_keeps_segment() {
        let mut t = Timer::new();
        let a = task(7, 1, "A");
        t.handle(Action::Select(7), now(0, 0), Some(a.clone()));
        t.handle(Action::Play, now(1_000_000, 0), Some(a));
        let snapshot = t.snapshot();
        // Process restarts 30 seconds later: new monotonic origin, wall +30s.
        let restored = Timer::from_snapshot(&snapshot, now(1_030_000, 100));
        assert!(restored.is_running());
        assert_eq!(restored.active_segment_id(), Some(snapshot.active.as_ref().unwrap().segment_id));
        assert_eq!(restored.elapsed_ms(now(1_030_000, 100)), 30_000);
        assert_eq!(restored.elapsed_ms(now(1_031_000, 1_100)), 31_000);
    }

    #[test]
    fn snapshot_json_round_trip() {
        let mut t = Timer::new();
        let a = task(7, 1, "A");
        t.handle(Action::Select(7), now(0, 0), Some(a.clone()));
        t.handle(Action::Play, now(1_000_000, 0), Some(a));
        let json = serde_json::to_string(&t.snapshot()).unwrap();
        let snap: TimerSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(snap.parent.unwrap().id, 7);
    }

    #[test]
    fn adopt_remote_counts_from_original_start() {
        let mut t = Timer::new();
        let a = task(9, 3, "远程任务");
        let seg = Uuid::new_v4();
        t.adopt_running(a, seg, 1_000_000, Some(55), now(1_060_000, 500));
        assert!(t.is_running());
        assert_eq!(t.elapsed_ms(now(1_060_000, 500)), 60_000);
        assert_eq!(t.active_segment_id(), Some(seg));
    }

    #[test]
    fn away_review_include_example_is_42_minutes() {
        let mut t = Timer::new();
        let a = task(1001, 7, "DuckDB 性能优化");
        let start = 9 * 3_600_000;
        t.handle(Action::Select(1001), now(start, 0), Some(a.clone()));
        t.handle(Action::Play, now(start, 0), Some(a));
        // 09:30 last input, threshold reached at 09:35.
        assert!(t.enter_away(now(start + 35 * 60_000, 35 * 60_000), start + 30 * 60_000, AwayReason::Idle));
        assert!(t.is_away());
        // Frozen: still 30 minutes at 09:42, no remote effect emitted.
        assert_eq!(t.elapsed_ms(now(start + 42 * 60_000, 42 * 60_000)), 30 * 60_000);
        assert_eq!(t.frozen_round_ms(), Some(30 * 60_000));
        // Return at 09:42.
        assert!(t.enter_review(start + 42 * 60_000));
        assert!(t.is_review());
        assert_eq!(t.elapsed_ms(now(start + 44 * 60_000, 44 * 60_000)), 30 * 60_000);
        let (effect, total) = t
            .resolve_review(ReviewDecision::Include, now(start + 44 * 60_000, 44 * 60_000))
            .expect("resolved");
        let TimerEffect::FinishSegment {
            ended_at_ms,
            elapsed_ms,
            started_at_ms,
            ..
        } = effect
        else {
            panic!("expected finish");
        };
        assert_eq!(started_at_ms, start);
        assert_eq!(ended_at_ms, start + 42 * 60_000);
        assert_eq!(elapsed_ms, 42 * 60_000);
        assert_eq!(total, 42 * 60_000);
        assert!(t.is_paused());
        assert_eq!(t.elapsed_ms(now(start + 44 * 60_000, 44 * 60_000)), 42 * 60_000);
    }

    #[test]
    fn away_review_rest_example_is_30_minutes() {
        let mut t = Timer::new();
        let a = task(1, 1, "A");
        let start = 9 * 3_600_000;
        t.handle(Action::Select(1), now(start, 0), Some(a.clone()));
        t.handle(Action::Play, now(start, 0), Some(a));
        t.enter_away(now(start + 35 * 60_000, 0), start + 30 * 60_000, AwayReason::Idle);
        t.enter_review(start + 42 * 60_000);
        let (effect, total) = t
            .resolve_review(ReviewDecision::Rest, now(start + 44 * 60_000, 0))
            .expect("resolved");
        let TimerEffect::FinishSegment {
            ended_at_ms,
            elapsed_ms,
            ..
        } = effect
        else {
            panic!("expected finish");
        };
        assert_eq!(ended_at_ms, start + 30 * 60_000);
        assert_eq!(elapsed_ms, 30 * 60_000);
        assert_eq!(total, 30 * 60_000);
        assert_eq!(t.snapshot().state, Some(TimerState::Paused { parent: 1, elapsed_ms: 30 * 60_000 }));
    }

    #[test]
    fn continue_after_review_starts_at_click_time() {
        let mut t = Timer::new();
        let a = task(1, 1, "A");
        let start = 9 * 3_600_000;
        t.handle(Action::Select(1), now(start, 0), Some(a.clone()));
        t.handle(Action::Play, now(start, 0), Some(a));
        t.enter_away(now(start + 35 * 60_000, 0), start + 30 * 60_000, AwayReason::Idle);
        t.enter_review(start + 42 * 60_000);
        t.resolve_review(ReviewDecision::Include, now(start + 44 * 60_000, 0));
        let click_ms = start + 44 * 60_000;
        let effect = t
            .continue_round_at(click_ms, now(click_ms, 0))
            .expect("continue");
        let TimerEffect::StartSegment {
            started_at_ms,
            round_prior_ms,
            ..
        } = effect
        else {
            panic!("expected start");
        };
        assert_eq!(started_at_ms, click_ms);
        assert_eq!(round_prior_ms, 42 * 60_000);
        assert!(t.is_running());
        assert_eq!(t.elapsed_ms(now(click_ms + 60_000, 60_000)), 43 * 60_000);
    }

    #[test]
    fn frozen_review_snapshot_is_not_extended_by_restore() {
        let mut t = Timer::new();
        let a = task(1, 1, "A");
        let start = 9 * 3_600_000;
        t.handle(Action::Select(1), now(start, 0), Some(a.clone()));
        t.handle(Action::Play, now(start, 0), Some(a));
        t.enter_away(now(start + 35 * 60_000, 0), start + 30 * 60_000, AwayReason::Idle);
        t.enter_review(start + 42 * 60_000);
        let snapshot = t.snapshot();
        // Restored ten minutes later; the pending interval stays 30–42.
        let restored = Timer::from_snapshot(&snapshot, now(start + 52 * 60_000, 1_000));
        assert!(restored.is_review());
        assert_eq!(restored.elapsed_ms(now(start + 52 * 60_000, 1_000)), 30 * 60_000);
        let info = restored.review().expect("review");
        assert_eq!(info.away_start_ms, start + 30 * 60_000);
        assert_eq!(info.returned_at_ms, Some(start + 42 * 60_000));
    }

    #[test]
    fn merge_away_start_keeps_earlier_instant() {
        let mut t = Timer::new();
        let a = task(1, 1, "A");
        let start = 9 * 3_600_000;
        t.handle(Action::Select(1), now(start, 0), Some(a.clone()));
        t.handle(Action::Play, now(start, 0), Some(a));
        t.enter_away(now(start + 35 * 60_000, 0), start + 30 * 60_000, AwayReason::Idle);
        assert!(t.merge_away_start(start + 28 * 60_000));
        assert_eq!(t.review().unwrap().away_start_ms, start + 28 * 60_000);
        assert_eq!(t.elapsed_ms(now(start + 40 * 60_000, 0)), 28 * 60_000);
        assert!(!t.merge_away_start(start + 31 * 60_000));
    }

    #[test]
    fn actions_during_away_do_not_skip_review() {
        let mut t = Timer::new();
        let a = task(1, 1, "A");
        let start = 9 * 3_600_000;
        t.handle(Action::Select(1), now(start, 0), Some(a.clone()));
        t.handle(Action::Play, now(start, 0), Some(a));
        t.enter_away(now(start + 35 * 60_000, 0), start + 30 * 60_000, AwayReason::Idle);
        for action in [Action::Pause, Action::Stop] {
            let step = t.handle(action, now(start + 36 * 60_000, 0), None);
            assert!(step.effects.is_empty());
            assert!(t.is_away());
        }
        let b = task(2, 1, "B");
        let step = t.handle(Action::Select(2), now(start + 36 * 60_000, 0), Some(b));
        assert!(step.effects.is_empty());
        assert!(t.is_away());
        assert_eq!(t.selected_id(), Some(1));
    }

    #[test]
    fn format_hm_truncates_and_does_not_wrap_after_99_hours() {
        assert_eq!(format_hm(30 * 60_000 + 18_000), "00:30");
        assert_eq!(format_hm(59 * 60_000 + 59_999), "00:59");
        assert_eq!(format_hm(100 * 3_600_000 + 61_000), "100:01");
    }

    #[test]
    fn format_compact_switches_units_by_duration() {
        // under one hour -> MM:SS
        assert_eq!(format_compact(0), "00:00");
        assert_eq!(format_compact(30_000), "00:30");
        assert_eq!(format_compact(30 * 60_000 + 18_000), "30:18");
        assert_eq!(format_compact(59 * 60_000 + 59_999), "59:59");
        // one hour to under 24 hours -> HH:MM
        assert_eq!(format_compact(3_600_000), "01:00");
        assert_eq!(format_compact(3_600_000 + 59_999), "01:00");
        assert_eq!(format_compact(23 * 3_600_000 + 59 * 60_000), "23:59");
        // 24 hours and above -> {days}d:{hours}
        assert_eq!(format_compact(24 * 3_600_000), "1d:00");
        assert_eq!(format_compact(24 * 3_600_000 + 5 * 3_600_000 + 59 * 60_000), "1d:05");
        assert_eq!(format_compact(72 * 3_600_000 + 3_600_000), "3d:01");
    }

    #[test]
    fn marker_round_trip_and_title_format() {
        let marker = SessionMarker { session: Uuid::new_v4(), owner: "fw-abc".into(), parent: 1001 };
        let text = marker.description();
        assert!(text.starts_with("focus-session="));
        assert_eq!(parse_marker(&text), Some(marker));
        assert_eq!(parse_marker("hello"), None);
        assert!(format_hms(1000 * 60 * 60 * 100 + 61_000).starts_with("100:01:01"));
        assert_eq!(format_hms(0), "00:00:00");
    }
}
