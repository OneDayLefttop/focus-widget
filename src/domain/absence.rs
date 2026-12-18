//! Pure idle/absence logic. No system calls live here: callers pass clock
//! readings and input timestamps, which keeps threshold and interval behavior
//! testable with a simulated clock.

use crate::domain::timer::{AwayReason, Now};

/// Idle origin is the later of the last input time and the current segment
/// start, so time before the segment began never counts as idle.
pub fn idle_origin_ms(last_input_ms: i64, segment_start_ms: i64) -> i64 {
    last_input_ms.max(segment_start_ms)
}

/// Idle duration truncated to whole seconds, matching the "按截断后的时长"
/// rule in the design document.
pub fn truncated_idle_ms(now_ms: i64, origin_ms: i64) -> u64 {
    let ms = now_ms.saturating_sub(origin_ms).max(0) as u64;
    ms / 1000 * 1000
}

/// True when the truncated idle duration has reached the threshold.
pub fn is_idle(
    now: Now,
    last_input_ms: i64,
    segment_start_ms: i64,
    threshold_ms: u64,
) -> bool {
    let origin = idle_origin_ms(last_input_ms, segment_start_ms);
    truncated_idle_ms(now.wall_ms, origin) >= threshold_ms
}

/// First observed return point: sampling only exposes the last input time, so
/// continuous input makes this an approximation.
pub fn return_point_ms(now_ms: i64, idle_ms: u64) -> i64 {
    now_ms.saturating_sub(i64::try_from(idle_ms).unwrap_or(i64::MAX))
}

/// Keep the earlier away start when the user is already away.
pub fn merge_away_start(existing_ms: Option<i64>, event_ms: i64) -> i64 {
    match existing_ms {
        Some(existing) => existing.min(event_ms),
        None => event_ms,
    }
}

/// All stored intervals are left-closed and right-open.
pub fn interval_contains(start_ms: i64, end_ms: i64, t_ms: i64) -> bool {
    t_ms >= start_ms && t_ms < end_ms
}

/// Duration of a review interval, clamped to non-negative.
pub fn interval_ms(start_ms: i64, end_ms: i64) -> u64 {
    end_ms.saturating_sub(start_ms).max(0) as u64
}

/// Human readable local range. Cross-day ranges show both dates.
pub fn format_local_range(start_ms: i64, end_ms: i64) -> String {
    let Some(start) = local_zoned(start_ms) else {
        return "--:––".to_string();
    };
    let Some(end) = local_zoned(end_ms) else {
        return "--:––".to_string();
    };
    let start_clock = format!("{:02}:{:02}", start.hour(), start.minute());
    let end_clock = format!("{:02}:{:02}", end.hour(), end.minute());
    if (start.year(), start.month(), start.day()) == (end.year(), end.month(), end.day()) {
        format!("{start_clock}–{end_clock}")
    } else {
        format!(
            "{:02}-{:02} {start_clock}–{:02}-{:02} {end_clock}",
            start.month(),
            start.day(),
            end.month(),
            end.day()
        )
    }
}

/// Reason label shown in tooltips and the review card.
pub fn reason_label(reason: AwayReason) -> &'static str {
    match reason {
        AwayReason::Idle => "检测到空闲",
        AwayReason::Locked => "屏幕已锁定",
        AwayReason::Suspended => "系统已休眠",
    }
}

fn local_zoned(ms: i64) -> Option<jiff::Zoned> {
    jiff::Timestamp::from_millisecond(ms)
        .ok()
        .map(|ts| ts.to_zoned(jiff::tz::TimeZone::system()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now(wall_ms: i64) -> Now {
        Now {
            wall_ms,
            mono_ms: wall_ms.max(0) as u64,
        }
    }

    #[test]
    fn idle_origin_is_max_of_input_and_segment_start() {
        assert_eq!(idle_origin_ms(1_000, 5_000), 5_000);
        assert_eq!(idle_origin_ms(9_000, 5_000), 9_000);
    }

    #[test]
    fn threshold_uses_truncated_duration() {
        let threshold = 5 * 60_000;
        // 09:30:00 last input, 09:34:59.999 -> 4 min 59 s, not idle.
        assert!(!is_idle(
            now(9 * 3_600_000 + 4 * 60_000 + 59_999),
            9 * 3_600_000,
            9 * 3_600_000,
            threshold
        ));
        // 09:35:00 -> exactly 5 min, idle.
        assert!(is_idle(
            now(9 * 3_600_000 + 5 * 60_000),
            9 * 3_600_000,
            9 * 3_600_000,
            threshold
        ));
    }

    #[test]
    fn idle_before_segment_start_uses_segment_start() {
        // Last input at 08:00, segment started 09:00. At 09:03 the idle
        // duration is 3 minutes, not 63.
        assert!(!is_idle(
            now(9 * 3_600_000 + 3 * 60_000),
            8 * 3_600_000,
            9 * 3_600_000,
            5 * 60_000
        ));
        assert!(is_idle(
            now(9 * 3_600_000 + 5 * 60_000),
            8 * 3_600_000,
            9 * 3_600_000,
            5 * 60_000
        ));
    }

    #[test]
    fn return_point_is_now_minus_idle() {
        assert_eq!(return_point_ms(10_000, 2_500), 7_500);
    }

    #[test]
    fn merging_keeps_earlier_start() {
        assert_eq!(merge_away_start(None, 100), 100);
        assert_eq!(merge_away_start(Some(100), 50), 50);
        assert_eq!(merge_away_start(Some(100), 150), 100);
    }

    #[test]
    fn intervals_are_left_closed_right_open() {
        assert!(interval_contains(10, 20, 10));
        assert!(interval_contains(10, 20, 19));
        assert!(!interval_contains(10, 20, 20));
        assert!(!interval_contains(10, 20, 9));
        assert_eq!(interval_ms(10, 25), 15);
        assert_eq!(interval_ms(25, 10), 0);
    }
}
