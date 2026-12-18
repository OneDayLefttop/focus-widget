//! Session lock/unlock and power suspend/resume notifications.
//!
//! A hidden top-level window receives `WM_WTSSESSION_CHANGE` and
//! `WM_POWERBROADCAST`. The window lives on a dedicated thread with its own
//! message loop; events are forwarded to the application through an
//! async channel. The monitor is dropped (and the window destroyed) when the
//! application exits.

/// Raw session/power event. The application merges these with idle sampling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEvent {
    Lock,
    Unlock,
    Suspend,
    ResumeAutomatic,
    Logoff,
}

#[cfg(windows)]
mod windows_impl {
    use super::SessionEvent;
    use async_channel::Sender;
    use std::sync::OnceLock;
    use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::RemoteDesktop::{
        NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
        WTSUnRegisterSessionNotification,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostMessageW,
        PostQuitMessage, RegisterClassW, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE,
        WM_DESTROY, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_OVERLAPPED,
        WTS_SESSION_LOCK, WTS_SESSION_LOGOFF, WTS_SESSION_UNLOCK, PBT_APMRESUMEAUTOMATIC,
        PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
    };
    use windows::core::{HSTRING, PCWSTR};

    static EVENTS: OnceLock<Sender<SessionEvent>> = OnceLock::new();

    fn send(event: SessionEvent) {
        if let Some(tx) = EVENTS.get() {
            let _ = tx.try_send(event);
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_WTSSESSION_CHANGE => {
                match wparam.0 as u32 {
                    WTS_SESSION_LOCK => send(SessionEvent::Lock),
                    WTS_SESSION_UNLOCK => send(SessionEvent::Unlock),
                    WTS_SESSION_LOGOFF => send(SessionEvent::Logoff),
                    _ => {}
                }
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                match wparam.0 as u32 {
                    PBT_APMSUSPEND => send(SessionEvent::Suspend),
                    PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => {
                        send(SessionEvent::ResumeAutomatic)
                    }
                    _ => {}
                }
                LRESULT(1)
            }
            WM_CLOSE => {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe {
                    let _ = WTSUnRegisterSessionNotification(hwnd);
                    PostQuitMessage(0);
                }
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    pub struct SessionMonitor {
        hwnd: isize,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl SessionMonitor {
        pub fn start(tx: Sender<SessionEvent>) -> Option<Self> {
            let _ = EVENTS.set(tx);
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let join = std::thread::Builder::new()
                .name("focus-session".into())
                .spawn(move || run(ready_tx))
                .ok()?;
            let hwnd = match ready_rx.recv() {
                Ok(Ok(hwnd)) => hwnd,
                Ok(Err(err)) => {
                    log::warn!("session monitor failed: {err}");
                    return None;
                }
                Err(_) => return None,
            };
            Some(Self {
                hwnd,
                join: Some(join),
            })
        }
    }

    impl Drop for SessionMonitor {
        fn drop(&mut self) {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(self.hwnd as *mut _)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn run(ready: std::sync::mpsc::Sender<Result<isize, String>>) {
        unsafe {
            let class = HSTRING::from("FocusWidgetSessionMonitor");
            let hinstance: HINSTANCE = GetModuleHandleW(None)
                .map(|module| HINSTANCE(module.0))
                .unwrap_or_default();
            let wc = WNDCLASSW {
                style: Default::default(),
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: Default::default(),
                hCursor: Default::default(),
                hbrBackground: Default::default(),
                lpszMenuName: PCWSTR::null(),
                lpszClassName: PCWSTR(class.as_ptr()),
            };
            // A second monitor in the same process reuses the already
            // registered class, so a zero atom is not fatal here.
            let _ = RegisterClassW(&wc);
            let title = HSTRING::from("Focus Widget Session Monitor");
            let hwnd = match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            ) {
                Ok(hwnd) => hwnd,
                Err(err) => {
                    let _ = ready.send(Err(err.to_string()));
                    return;
                }
            };
            let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
            let _ = ready.send(Ok(hwnd.0 as isize));
            let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

#[cfg(windows)]
pub use windows_impl::SessionMonitor;

#[cfg(not(windows))]
pub struct SessionMonitor;

#[cfg(not(windows))]
impl SessionMonitor {
    pub fn start(_tx: async_channel::Sender<SessionEvent>) -> Option<Self> {
        None
    }
}
