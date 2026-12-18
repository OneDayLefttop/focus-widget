pub mod absence;
pub mod session;
pub mod timer;

pub use absence::{
    format_local_range, idle_origin_ms, interval_contains, interval_ms, is_idle, merge_away_start,
    reason_label, return_point_ms, truncated_idle_ms,
};
pub use session::{
    format_marker, parse_marker, parse_task_time, segment_title, SessionMarker, TITLE_PREFIX,
};
pub use timer::{
    Action, ActiveSegment, AwayReason, ClockNotice, Now, ReviewDecision, ReviewInfo, Step,
    SyncState, TaskRef, Timer, TimerEffect, TimerSnapshot, TimerState, format_compact, format_hm,
    format_hms,
};
