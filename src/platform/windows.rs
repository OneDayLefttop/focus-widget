//! Windows-specific helpers: monotonic wall clock, single instance,
//! Credential Manager, topmost windows, work-area clamping and popup placement.

pub mod idle;
pub mod session;

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui::Window;

use crate::domain::timer::Now;

// ---------------------------------------------------------------------------
// Clock
// ---------------------------------------------------------------------------

fn mono_origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// Current wall-clock UTC milliseconds and monotonic milliseconds.
pub fn now() -> Now {
    let wall_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let mono_ms = mono_origin().elapsed().as_millis() as u64;
    Now { wall_ms, mono_ms }
}

// ---------------------------------------------------------------------------
// HWND helpers
// ---------------------------------------------------------------------------

/// Raw HWND of a GPUI window.
pub fn hwnd_of(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = <Window as HasWindowHandle>::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

#[cfg(windows)]
fn hwnd_from_raw(raw: isize) -> windows::Win32::Foundation::HWND {
    windows::Win32::Foundation::HWND(raw as *mut core::ffi::c_void)
}

/// Apply or remove the always-on-top state without activating the window.
#[cfg(windows)]
pub fn set_topmost(raw_hwnd: isize, topmost: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOOWNERZORDER,
        SetWindowPos,
    };
    let hwnd = hwnd_from_raw(raw_hwnd);
    let insert_after = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(insert_after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

/// Start a native window move loop from a custom drag region.
#[cfg(windows)]
pub fn begin_window_drag(raw_hwnd: isize) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
    use windows::Win32::UI::WindowsAndMessaging::{
        HTCAPTION, PostMessageW, WM_NCLBUTTONDOWN,
    };
    let hwnd = hwnd_from_raw(raw_hwnd);
    unsafe {
        let _ = ReleaseCapture();
        // Post instead of Send: SendMessage would run the native move loop
        // re-entrantly inside the GPUI mouse-down handler while the App is
        // still mutably borrowed, which drops all move events.
        let _ = PostMessageW(
            Some(hwnd),
            WM_NCLBUTTONDOWN,
            WPARAM(HTCAPTION as usize),
            LPARAM(0),
        );
    }
}

/// Ask DWM for rounded corners on Windows 11; silently ignored on older builds.
#[cfg(windows)]
pub fn apply_rounded_corners(raw_hwnd: isize) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    let value = DWMWCP_ROUND;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd_from_raw(raw_hwnd),
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &value as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&value) as u32,
        );
    }
}

/// Hide the 1px DWM window outline (Windows 11 draws a light highlight around
/// regular windows, visible as white flecks at rounded corners on dark UI).
#[cfg(windows)]
pub fn hide_window_border(raw_hwnd: isize) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DwmSetWindowAttribute,
    };
    let value: u32 = DWMWA_COLOR_NONE;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd_from_raw(raw_hwnd),
            DWMWA_BORDER_COLOR,
            &value as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&value) as u32,
        );
    }
}

/// Open a URL in the default browser.
#[cfg(windows)]
pub fn open_url(url: &str) -> bool {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR};
    let op = HSTRING::from("open");
    let file = HSTRING::from(url);
    let result = unsafe {
        ShellExecuteW(
            None,
            &op,
            &file,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    result.0 as isize > 32
}

// ---------------------------------------------------------------------------
// Work areas & popup placement
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkArea {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    /// DPI scale factor of the monitor (96 DPI = 1.0).
    pub scale: f32,
}

impl WorkArea {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

#[cfg(windows)]
fn monitor_work_area(hmonitor: windows::Win32::Graphics::Gdi::HMONITOR, hwnd_for_dpi: Option<isize>) -> Option<WorkArea> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
    use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GetMonitorInfoW(hmonitor, &mut info) };
    if !ok.as_bool() {
        return None;
    }
    let dpi = match hwnd_for_dpi {
        Some(raw) => unsafe { GetDpiForWindow(hwnd_from_raw(raw)) },
        None => unsafe { GetDpiForSystem() },
    };
    let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
    let rect: RECT = info.rcWork;
    Some(WorkArea {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
        scale,
    })
}

/// Work area of the monitor that currently hosts the given window.
#[cfg(windows)]
pub fn work_area_for_hwnd(raw_hwnd: isize) -> Option<WorkArea> {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
    let hwnd = hwnd_from_raw(raw_hwnd);
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    monitor_work_area(monitor, Some(raw_hwnd))
}

/// Work area of the primary monitor.
#[cfg(windows)]
pub fn primary_work_area() -> Option<WorkArea> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
    let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
    monitor_work_area(monitor, None)
}

/// Physical window rectangle: (left, top, right, bottom).
#[cfg(windows)]
pub fn window_physical_rect(raw_hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd_from_raw(raw_hwnd), &mut rect) }.ok()?;
    Some((rect.left, rect.top, rect.right, rect.bottom))
}

/// Client area origin and size in physical pixels: (left, top, width, height).
#[cfg(windows)]
fn client_rect_on_screen(raw_hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    let hwnd = hwnd_from_raw(raw_hwnd);
    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect) }.ok()?;
    let mut origin = POINT { x: 0, y: 0 };
    let ok = unsafe { ClientToScreen(hwnd, &mut origin) };
    if !ok.as_bool() {
        return None;
    }
    Some((origin.x, origin.y, rect.right - rect.left, rect.bottom - rect.top))
}

/// Physical menu/picker placement derived from an anchor window.
#[derive(Clone, Copy, Debug)]
pub struct PopupPlacement {
    /// Logical coordinates for GPUI `WindowBounds`.
    pub x: f32,
    pub y: f32,
    pub scale: f32,
}

/// Place a popup of `width_logical` x `height_logical` near the bottom edge of
/// `anchor_hwnd`. Opens above the anchor when there is not enough room below.
#[cfg(windows)]
pub fn place_popup_vertical(
    anchor_hwnd: isize,
    width_logical: f32,
    height_logical: f32,
    gap_logical: f32,
) -> Option<PopupPlacement> {
    let (left, top, width, height) = client_rect_on_screen(anchor_hwnd)?;
    let work = work_area_for_hwnd(anchor_hwnd)?;
    let scale = work.scale.max(0.5);
    let ax = left as f32 / scale;
    let ay = top as f32 / scale;
    let ah = height as f32 / scale;
    let _ = width;
    let wl = work.left as f32 / scale;
    let wt = work.top as f32 / scale;
    let wr = work.right as f32 / scale;
    let wb = work.bottom as f32 / scale;

    let space_below = wb - (ay + ah);
    let space_above = ay - wt;
    let y = if space_below >= height_logical + gap_logical || space_below >= space_above {
        ay + ah + gap_logical
    } else {
        ay - height_logical - gap_logical
    };
    let y = y.clamp(wt, (wb - height_logical).max(wt));
    let x = ax.clamp(wl, (wr - width_logical).max(wl));
    Some(PopupPlacement { x, y, scale })
}

/// Place the idle review card 8 px from the bar. It is left-aligned with the
/// bar by default and right-aligned when the work area has no room on the
/// right. It opens below the bar, or above when there is not enough room.
#[cfg(windows)]
pub fn place_review_card(
    anchor_hwnd: isize,
    width_logical: f32,
    height_logical: f32,
    gap_logical: f32,
) -> Option<PopupPlacement> {
    let (left, top, width, height) = client_rect_on_screen(anchor_hwnd)?;
    let work = work_area_for_hwnd(anchor_hwnd)?;
    let scale = work.scale.max(0.5);
    let ax = left as f32 / scale;
    let ay = top as f32 / scale;
    let ah = height as f32 / scale;
    let aw = width as f32 / scale;
    let wl = work.left as f32 / scale;
    let wt = work.top as f32 / scale;
    let wr = work.right as f32 / scale;
    let wb = work.bottom as f32 / scale;

    let mut x = ax;
    if x + width_logical > wr {
        x = ax + aw - width_logical;
    }
    let x = x.clamp(wl, (wr - width_logical).max(wl));

    let space_below = wb - (ay + ah);
    let space_above = ay - wt;
    let y = if space_below >= height_logical + gap_logical || space_below >= space_above {
        ay + ah + gap_logical
    } else {
        ay - height_logical - gap_logical
    };
    let y = y.clamp(wt, (wb - height_logical).max(wt));
    Some(PopupPlacement { x, y, scale })
}

/// Hide or show a window without activating it. Used for the reusable
/// tooltip popup so hover changes never create/destroy windows repeatedly.
#[cfg(windows)]
pub fn show_window_no_activate(raw_hwnd: isize, show: bool) {
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNOACTIVATE, ShowWindow};
    let cmd = if show { SW_SHOWNOACTIVATE } else { SW_HIDE };
    unsafe {
        let _ = ShowWindow(hwnd_from_raw(raw_hwnd), cmd);
    }
}

/// True when the mouse cursor is inside the client area of the window.
#[cfg(windows)]
pub fn cursor_in_client(raw_hwnd: isize) -> bool {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let Some((left, top, width, height)) = client_rect_on_screen(raw_hwnd) else {
        return false;
    };
    let mut point = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut point) }.is_err() {
        return false;
    }
    let x = point.x - left;
    let y = point.y - top;
    x >= 0 && y >= 0 && x < width && y < height
}

/// True when Windows is configured to use the light app theme for this user.
/// Defaults to light when the registry value is missing.
#[cfg(windows)]
pub fn system_uses_light_theme() -> bool {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::PCWSTR;
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let value: Vec<u16> = "AppsUseLightTheme"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut data: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if status == ERROR_SUCCESS {
        data != 0
    } else {
        true
    }
}

/// Raw HWND of the current foreground window, or None when unavailable.
#[cfg(windows)]
pub fn foreground_window() -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.is_invalid() {
        None
    } else {
        Some(hwnd.0 as isize)
    }
}

/// Place a popup near a point given in the anchor window's logical coordinates
/// (used for right-click menus).#[cfg(windows)]
pub fn place_popup_at_local_point(
    anchor_hwnd: isize,
    local_x: f32,
    local_y: f32,
    width_logical: f32,
    height_logical: f32,
) -> Option<PopupPlacement> {
    let (left, top, _, _) = client_rect_on_screen(anchor_hwnd)?;
    let work = work_area_for_hwnd(anchor_hwnd)?;
    let scale = work.scale.max(0.5);
    let px = left as f32 / scale + local_x;
    let py = top as f32 / scale + local_y;
    let wl = work.left as f32 / scale;
    let wt = work.top as f32 / scale;
    let wr = work.right as f32 / scale;
    let wb = work.bottom as f32 / scale;
    let mut x = px;
    let mut y = py;
    if x + width_logical > wr {
        x = px - width_logical;
    }
    if y + height_logical > wb {
        y = py - height_logical;
    }
    let x = x.clamp(wl, (wr - width_logical).max(wl));
    let y = y.clamp(wt, (wb - height_logical).max(wt));
    Some(PopupPlacement { x, y, scale })
}

/// Center a popup on the monitor that hosts the anchor window.
#[cfg(windows)]
pub fn center_popup_on_hwnd_monitor(
    anchor_hwnd: isize,
    width_logical: f32,
    height_logical: f32,
) -> Option<PopupPlacement> {
    let work = work_area_for_hwnd(anchor_hwnd)?;
    let scale = work.scale.max(0.5);
    let wl = work.left as f32 / scale;
    let wt = work.top as f32 / scale;
    let wr = work.right as f32 / scale;
    let wb = work.bottom as f32 / scale;
    let x = ((wl + wr - width_logical) / 2.0).clamp(wl, (wr - width_logical).max(wl));
    let y = ((wt + wb - height_logical) / 2.0).clamp(wt, (wb - height_logical).max(wt));
    Some(PopupPlacement { x, y, scale })
}

/// Move and resize a window using logical **client** coordinates on the given
/// scale. SetWindowPos operates on the outer window rect, so invisible frame
/// borders are added by the difference between the window and client rects
/// (the same adjustment GPUI performs internally). Without it the Compact
/// client area ends up smaller than Mini/design sizes.
#[cfg(windows)]
pub fn move_resize_window_logical(
    raw_hwnd: isize,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    scale: f32,
) -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowRect, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER,
        SetWindowPos,
    };
    let hwnd = hwnd_from_raw(raw_hwnd);
    let scale = scale.max(0.5);
    let (width_offset, height_offset) = unsafe {
        let mut window_rect = RECT::default();
        let mut client_rect = RECT::default();
        if GetWindowRect(hwnd, &mut window_rect).is_ok()
            && GetClientRect(hwnd, &mut client_rect).is_ok()
        {
            (
                (window_rect.right - window_rect.left) - (client_rect.right - client_rect.left),
                (window_rect.bottom - window_rect.top) - (client_rect.bottom - client_rect.top),
            )
        } else {
            (0, 0)
        }
    };
    let left_offset = width_offset / 2;
    let top_offset = height_offset / 2;
    let outer_x = (x * scale).round() as i32 - left_offset;
    let outer_y = (y * scale).round() as i32 - top_offset;
    let outer_w = (width * scale).round().max(1.0) as i32 + width_offset;
    let outer_h = (height * scale).round().max(1.0) as i32 + height_offset;
    let result = unsafe {
        SetWindowPos(
            hwnd,
            None,
            outer_x,
            outer_y,
            outer_w,
            outer_h,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        )
    };
    result.is_ok()
}

/// Clamp a window so that it fits inside its monitor's work area without
/// activating it. Used on startup, after drags and on DPI changes.
#[cfg(windows)]
pub fn clamp_window_to_work_area(raw_hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };
    let Some((left, top, right, bottom)) = window_physical_rect(raw_hwnd) else {
        return false;
    };
    let Some(work) = work_area_for_hwnd(raw_hwnd) else {
        return false;
    };
    let mut x = left;
    let mut y = top;
    if right > work.right {
        x -= right - work.right;
    }
    if x < work.left {
        x = work.left;
    }
    if bottom > work.bottom {
        y -= bottom - work.bottom;
    }
    if y < work.top {
        y = work.top;
    }
    if x == left && y == top {
        return false;
    }
    unsafe {
        let _ = SetWindowPos(
            hwnd_from_raw(raw_hwnd),
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    true
}

// ---------------------------------------------------------------------------
// Topmost fallback / non-Windows stubs (kept so tests compile cleanly)
// ---------------------------------------------------------------------------

#[cfg(not(windows))]
pub fn set_topmost(_raw_hwnd: isize, _topmost: bool) {}
#[cfg(not(windows))]
pub fn begin_window_drag(_raw_hwnd: isize) {}
#[cfg(not(windows))]
pub fn apply_rounded_corners(_raw_hwnd: isize) {}
#[cfg(not(windows))]
pub fn hide_window_border(_raw_hwnd: isize) {}
#[cfg(not(windows))]
pub fn open_url(_url: &str) -> bool {
    false
}
#[cfg(not(windows))]
pub fn work_area_for_hwnd(_raw_hwnd: isize) -> Option<WorkArea> {
    None
}
#[cfg(not(windows))]
pub fn primary_work_area() -> Option<WorkArea> {
    None
}
#[cfg(not(windows))]
pub fn window_physical_rect(_raw_hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    None
}
#[cfg(not(windows))]
pub fn place_popup_vertical(
    _anchor_hwnd: isize,
    _width_logical: f32,
    _height_logical: f32,
    _gap_logical: f32,
) -> Option<PopupPlacement> {
    None
}
#[cfg(not(windows))]
pub fn place_popup_at_local_point(
    _anchor_hwnd: isize,
    _local_x: f32,
    _local_y: f32,
    _width_logical: f32,
    _height_logical: f32,
) -> Option<PopupPlacement> {
    None
}
#[cfg(not(windows))]
pub fn place_review_card(
    _anchor_hwnd: isize,
    _width_logical: f32,
    _height_logical: f32,
    _gap_logical: f32,
) -> Option<PopupPlacement> {
    None
}
#[cfg(not(windows))]
pub fn show_window_no_activate(_raw_hwnd: isize, _show: bool) {}
#[cfg(not(windows))]
pub fn cursor_in_client(_raw_hwnd: isize) -> bool {
    false
}
#[cfg(not(windows))]
pub fn system_uses_light_theme() -> bool {
    true
}
#[cfg(not(windows))]
pub fn foreground_window() -> Option<isize> {
    None
}
#[cfg(not(windows))]
pub fn center_popup_on_hwnd_monitor(
    _anchor_hwnd: isize,
    _width_logical: f32,
    _height_logical: f32,
) -> Option<PopupPlacement> {
    None
}
#[cfg(not(windows))]
pub fn move_resize_window_logical(
    _raw_hwnd: isize,
    _x: f32,
    _y: f32,
    _width: f32,
    _height: f32,
    _scale: f32,
) -> bool {
    false
}
#[cfg(not(windows))]
pub fn clamp_window_to_work_area(_raw_hwnd: isize) -> bool {
    false
}

// ---------------------------------------------------------------------------
// Single instance
// ---------------------------------------------------------------------------

/// Holds the named mutex for the lifetime of the process.
pub struct SingleInstance {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}

/// Acquire the per-session single-instance mutex. Returns `None` when another
/// Focus Widget process already owns it.
#[cfg(windows)]
pub fn acquire_single_instance() -> Option<SingleInstance> {
    use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::HSTRING;
    let name = HSTRING::from("Local\\FocusWidget.SingleInstance");
    let handle = unsafe { CreateMutexW(None, false, &name) }.ok()?;
    let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if already {
        unsafe {
            let _ = CloseHandle(handle);
        }
        None
    } else {
        Some(SingleInstance { handle })
    }
}

#[cfg(not(windows))]
pub fn acquire_single_instance() -> Option<SingleInstance> {
    Some(SingleInstance {})
}

// ---------------------------------------------------------------------------
// Windows Credential Manager
// ---------------------------------------------------------------------------

pub struct WindowsCredentialStore;

impl WindowsCredentialStore {
    fn write_impl(&self, target: &str, secret: &str) -> Result<(), crate::platform::CredentialError> {
        #[cfg(windows)]
        {
            use windows::Win32::Security::Credentials::{
                CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
            };
            use windows::core::PWSTR;
            let mut target_w: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
            let mut user_w: Vec<u16> = "focus-widget".encode_utf16().chain(std::iter::once(0)).collect();
            let mut blob: Vec<u8> = secret.as_bytes().to_vec();
            let cred = CREDENTIALW {
                Flags: CRED_FLAGS(0),
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(target_w.as_mut_ptr()),
                Comment: PWSTR::null(),
                LastWritten: Default::default(),
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: if blob.is_empty() { std::ptr::null_mut() } else { blob.as_mut_ptr() },
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                AttributeCount: 0,
                Attributes: std::ptr::null_mut(),
                TargetAlias: PWSTR::null(),
                UserName: PWSTR(user_w.as_mut_ptr()),
            };
            let result = unsafe { CredWriteW(&cred, 0) };
            match result {
                Ok(()) => Ok(()),
                Err(err) => Err(crate::platform::CredentialError::Windows(redact_error(&err.to_string()))),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (target, secret);
            Err(crate::platform::CredentialError::Windows("仅支持 Windows".into()))
        }
    }

    fn read_impl(&self, target: &str) -> Result<Option<String>, crate::platform::CredentialError> {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::ERROR_NOT_FOUND;
            use windows::Win32::Security::Credentials::{
                CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
            };
            use windows::core::PCWSTR;
            let target_w: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
            let mut pcred: *mut CREDENTIALW = std::ptr::null_mut();
            let result = unsafe {
                CredReadW(
                    PCWSTR(target_w.as_ptr()),
                    CRED_TYPE_GENERIC,
                    None,
                    &mut pcred,
                )
            };
            match result {
                Ok(()) => {
                    if pcred.is_null() {
                        return Ok(None);
                    }
                    let cred = unsafe { &*pcred };
                    let bytes = if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
                        &[][..]
                    } else {
                        unsafe {
                            std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
                        }
                    };
                    let value = String::from_utf8(bytes.to_vec()).ok();
                    unsafe { CredFree(pcred as *const core::ffi::c_void) };
                    match value {
                        Some(secret) => Ok(Some(secret)),
                        None => Err(crate::platform::CredentialError::Windows(
                            "凭据内容不是有效的 UTF-8 文本".into(),
                        )),
                    }
                }
                Err(err) if err.code() == ERROR_NOT_FOUND.to_hresult() => Ok(None),
                Err(err) => Err(crate::platform::CredentialError::Windows(redact_error(&err.to_string()))),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = target;
            Ok(None)
        }
    }

    fn delete_impl(&self, target: &str) -> Result<(), crate::platform::CredentialError> {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::ERROR_NOT_FOUND;
            use windows::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};
            use windows::core::PCWSTR;
            let target_w: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
            let result = unsafe { CredDeleteW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, None) };
            match result {
                Ok(()) => Ok(()),
                Err(err) if err.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
                Err(err) => Err(crate::platform::CredentialError::Windows(redact_error(&err.to_string()))),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = target;
            Ok(())
        }
    }
}

/// Never include secret material in an error string; these errors come from
/// Win32 and contain only an error code description, but strip anything after
/// a newline just in case.
fn redact_error(message: &str) -> String {
    message.lines().next().unwrap_or("未知错误").to_string()
}

impl crate::platform::CredentialStore for WindowsCredentialStore {
    fn write(&self, target: &str, secret: &str) -> Result<(), crate::platform::CredentialError> {
        self.write_impl(target, secret)
    }

    fn read(&self, target: &str) -> Result<Option<String>, crate::platform::CredentialError> {
        self.read_impl(target)
    }

    fn delete(&self, target: &str) -> Result<(), crate::platform::CredentialError> {
        self.delete_impl(target)
    }
}

/// Convert a GPUI window's HWND into the `isize` form used by helpers above.
pub fn window_raw_hwnd(window: &Window) -> Option<isize> {
    hwnd_of(window)
}
