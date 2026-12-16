//! Session markers, title formatting and Vikunja timestamp helpers.

use jiff::{Timestamp, Zoned, tz::TimeZone};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Title prefix used for every task created by Focus Widget.
pub const TITLE_PREFIX: &str = "[Focus]";
/// Description marker prefix.
pub const SESSION_KEY: &str = "focus-session=";

/// Marker stored as plain text inside the created subtask description:
/// `focus-session=<uuid> owner=<owner> parent=<parent-id>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMarker {
    pub session: Uuid,
    pub owner: String,
    pub parent: i64,
}

impl SessionMarker {
    pub fn description(&self) -> String {
        format_marker(self)
    }
}

/// Render the canonical description text for a session marker.
pub fn format_marker(marker: &SessionMarker) -> String {
    format!(
        "focus-session={} owner={} parent={}",
        marker.session, marker.owner, marker.parent
    )
}

/// Parse a session marker from a task description. Returns `None` when the
/// text does not contain a complete marker owned by this application.
pub fn parse_marker(description: &str) -> Option<SessionMarker> {
    let mut session = None;
    let mut owner = None;
    let mut parent = None;
    for token in description.split_whitespace() {
        if let Some(value) = token.strip_prefix(SESSION_KEY) {
            session = Uuid::parse_str(value).ok();
        } else if let Some(value) = token.strip_prefix("owner=") {
            if !value.is_empty() {
                owner = Some(value.to_string());
            }
        } else if let Some(value) = token.strip_prefix("parent=") {
            parent = value.parse::<i64>().ok();
        }
    }
    Some(SessionMarker {
        session: session?,
        owner: owner?,
        parent: parent?,
    })
}

/// Returns true when a task looks like a timer subtask created by Focus Widget.
pub fn is_focus_task_description(description: &str) -> bool {
    parse_marker(description).is_some()
}

/// Parse a Vikunja timestamp into UTC milliseconds. Vikunja uses Go zero
/// timestamps (`0001-01-01T00:00:00Z`) for "unset"; those are treated as None.
pub fn parse_task_time(value: Option<&str>) -> Option<i64> {
    let value = value?.trim();
    if value.is_empty() {
        return None;
    }
    let ts: Timestamp = value.parse().ok()?;
    if ts.to_zoned(TimeZone::UTC).year() <= 1 {
        return None;
    }
    Some(ts.as_millisecond())
}

/// Format UTC milliseconds as RFC 3339 in UTC (as Vikunja expects).
pub fn format_utc(ms: i64) -> String {
    match Timestamp::from_millisecond(ms) {
        Ok(ts) => ts.to_string(),
        Err(_) => Timestamp::UNIX_EPOCH.to_string(),
    }
}

fn local_zoned(ms: i64) -> Option<Zoned> {
    Timestamp::from_millisecond(ms)
        .ok()
        .map(|ts| ts.to_zoned(TimeZone::system()))
}

fn local_clock(zoned: &Zoned) -> String {
    format!("{:02}:{:02}", zoned.hour(), zoned.minute())
}

fn local_date(zoned: &Zoned) -> (i16, i8, i8) {
    (zoned.year(), zoned.month(), zoned.day())
}

/// `HH:MM` of a UTC millisecond timestamp in the local time zone.
pub fn local_hhmm(ms: i64) -> String {
    local_zoned(ms)
        .map(|z| local_clock(&z))
        .unwrap_or_else(|| "--:--".to_string())
}

/// `YYYY-MM-DD HH:MM` local time for tooltips and recovery dialogs.
pub fn local_datetime(ms: i64) -> String {
    local_zoned(ms)
        .map(|z| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                z.year(),
                z.month(),
                z.day(),
                z.hour(),
                z.minute()
            )
        })
        .unwrap_or_else(|| "未知时间".to_string())
}

/// Compute the rounded minute count shown in finished subtask titles.
pub fn elapsed_minutes(elapsed_ms: u64) -> u64 {
    (elapsed_ms.saturating_add(30_000)) / 60_000
}

/// Build the subtask title from the parent task title.
///
/// * Running: `[Focus] 父任务标题 09:00 · 计时中`
/// * Finished same day: `[Focus] 父任务标题 09:00–09:25 · 25 min`
/// * Finished across midnight: `[Focus] 父任务标题 12-16 23:50–12-17 00:20 · 30 min`
///
/// An empty `parent_title` falls back to the time-only title.
pub fn segment_title(
    parent_title: &str,
    start_ms: i64,
    end_ms: Option<i64>,
    elapsed_ms: u64,
) -> String {
    let parent = parent_title.trim();
    let prefix = if parent.is_empty() {
        TITLE_PREFIX.to_string()
    } else {
        format!("{TITLE_PREFIX} {parent}")
    };
    let Some(start) = local_zoned(start_ms) else {
        return format!("{prefix} --:-- · 计时中");
    };
    let Some(end_ms) = end_ms else {
        return format!("{prefix} {} · 计时中", local_clock(&start));
    };
    let end = local_zoned(end_ms);
    let minutes = elapsed_minutes(elapsed_ms);
    match end {
        Some(end) if local_date(&start) == local_date(&end) => format!(
            "{prefix} {}–{} · {} min",
            local_clock(&start),
            local_clock(&end),
            minutes
        ),
        Some(end) => format!(
            "{prefix} {:02}-{:02} {}–{:02}-{:02} {} · {} min",
            start.month(),
            start.day(),
            local_clock(&start),
            end.month(),
            end.day(),
            local_clock(&end),
            minutes
        ),
        None => format!(
            "{prefix} {} · {} min",
            local_clock(&start),
            minutes
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The exact clock text depends on the local time zone, so these tests
    // assert the stable parts: parent title placement and time suffix shape.
    #[test]
    fn segment_title_starts_with_parent_title() {
        let start = 1_000_000;
        let running = segment_title("DuckDB 性能优化", start, None, 0);
        assert!(running.starts_with("[Focus] DuckDB 性能优化 "));
        assert!(running.ends_with("· 计时中"));

        let finished = segment_title("DuckDB 性能优化", start, Some(start + 25 * 60_000), 25 * 60_000);
        assert!(finished.starts_with("[Focus] DuckDB 性能优化 "));
        assert!(finished.contains('–'));
        assert!(finished.ends_with("· 25 min"));
    }

    #[test]
    fn segment_title_without_parent_keeps_time_only_format() {
        let start = 1_000_000;
        for empty in ["", "   "] {
            let running = segment_title(empty, start, None, 0);
            assert!(running.starts_with("[Focus] "));
            assert!(!running.starts_with("[Focus]  "), "no double space: {running}");
            assert!(running.ends_with("· 计时中"));
        }
    }
}

/// Parse a local `HH:MM` (today) or `YYYY-MM-DD HH:MM` input into UTC ms.
/// Used by the recovery dialog for confirming end times of stray records.
pub fn parse_local_end_time(input: &str, fallback_date_ms: i64) -> Option<i64> {
    let input = input.trim();
    let tz = TimeZone::system();
    if let Some((h, m)) = parse_hhmm(input) {
        let base = local_zoned(fallback_date_ms)?;
        let date = jiff::civil::Date::new(base.year(), base.month(), base.day()).ok()?;
        let time = jiff::civil::Time::new(h as i8, m as i8, 0, 0).ok()?;
        let dt = date.to_datetime(time);
        return dt.to_zoned(tz).ok().map(|z| z.timestamp().as_millisecond());
    }
    let (date_part, time_part) = input.split_once(' ')?;
    let mut d = date_part.split('-');
    let year: i16 = d.next()?.parse().ok()?;
    let month: i8 = d.next()?.parse().ok()?;
    let day: i8 = d.next()?.parse().ok()?;
    let (h, m) = parse_hhmm(time_part)?;
    let date = jiff::civil::Date::new(year, month, day).ok()?;
    let time = jiff::civil::Time::new(h as i8, m as i8, 0, 0).ok()?;
    date.to_datetime(time)
        .to_zoned(tz)
        .ok()
        .map(|z| z.timestamp().as_millisecond())
}

fn parse_hhmm(value: &str) -> Option<(u8, u8)> {
    let (h, m) = value.trim().split_once(':')?;
    if h.len() > 2 || m.len() != 2 {
        return None;
    }
    let h: u8 = h.parse().ok()?;
    let m: u8 = m.parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    Some((h, m))
}
