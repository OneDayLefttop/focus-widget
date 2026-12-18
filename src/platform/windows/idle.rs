//! Idle input sampling for the current Windows session.
//!
//! `GetLastInputInfo` reports the tick count of the last keyboard/mouse
//! input. `GetTickCount` is a 32-bit value that wraps every ~49.7 days, so the
//! difference is computed with `wrapping_sub`. Read failures are reported as
//! `None` ("unavailable"), never as "the user returned".

use crate::domain::timer::Now;

/// A single idle sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdleSample {
    /// Milliseconds since the last user input, or `None` when the API failed.
    pub idle_ms: Option<u64>,
    /// Wall-clock reading used for this sample.
    pub now_ms: i64,
}

impl IdleSample {
    /// Wall-clock timestamp of the last input, when known.
    pub fn last_input_ms(&self) -> Option<i64> {
        self.idle_ms
            .map(|idle| self.now_ms.saturating_sub(i64::try_from(idle).unwrap_or(i64::MAX)))
    }
}

/// Idle values above this are treated as abnormal (e.g. a tick-count jump or
/// a corrupted reading) and reported as unavailable.
const MAX_IDLE_MS: u64 = 24 * 60 * 60 * 1000;

#[cfg(windows)]
pub fn sample_idle() -> IdleSample {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    let now_ms = crate::platform::now().wall_ms;
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    let ok = unsafe { GetLastInputInfo(&mut info) };
    if !ok.as_bool() {
        return IdleSample {
            idle_ms: None,
            now_ms,
        };
    }
    let tick = unsafe { GetTickCount() };
    let elapsed = tick.wrapping_sub(info.dwTime) as u64;
    if elapsed > MAX_IDLE_MS {
        return IdleSample {
            idle_ms: None,
            now_ms,
        };
    }
    IdleSample {
        idle_ms: Some(elapsed),
        now_ms,
    }
}

#[cfg(not(windows))]
pub fn sample_idle() -> IdleSample {
    IdleSample {
        idle_ms: None,
        now_ms: crate::platform::now().wall_ms,
    }
}

/// Convenience for callers that already have a `Now`.
pub fn sample_idle_at(now: Now) -> IdleSample {
    let _ = now;
    sample_idle()
}
