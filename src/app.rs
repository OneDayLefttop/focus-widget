//! Shared application state, controller logic and window coordination.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gpui::{
    AnyWindowHandle, AppContext, Bounds, Context, Entity, Global, Pixels, Point, TitlebarOptions,
    WeakEntity, Window, WindowBounds, WindowKind, WindowOptions, point, px, size,
};
use gpui::TaskExt as _;
use uuid::Uuid;

use crate::api::client::{ConnectionReport, normalize_api_url, task_web_url};
use crate::api::tasks::{Project, Task};
use crate::domain::absence::{idle_origin_ms, is_idle};
use crate::domain::session::{parse_local_end_time, segment_title};
use crate::domain::timer::{
    Action, AwayReason, ClockNotice, ReviewDecision, Step, SyncState, TaskRef, Timer, TimerEffect,
};
use crate::platform::{self, CredentialStore};
use crate::platform::windows::idle::{IdleSample, sample_idle};
use crate::platform::windows::session::{SessionEvent, SessionMonitor};
use crate::secret::SecretString;
use crate::storage::config::{
    AppConfig, IdlePrefs, ThemeMode, WidgetMode, default_config_path, default_data_dir,
};
use crate::storage::journal::{Journal, ReviewRecord, SegmentRecord};
use crate::sync::worker::{
    CheckPurpose, CloseDecision, InstanceConnection, OpenRecord, WorkerCommand, WorkerEvent,
    WorkerHandle, spawn_worker,
};
use crate::ui::bar::BarView;
use crate::ui::dialog::DialogView;
use crate::ui::icons;
use crate::ui::idle_review::ReviewView;
use crate::ui::menu::{MenuAction, MenuView};
use crate::ui::picker::PickerView;
use crate::ui::settings::{SettingsDraft, SettingsView};
use crate::ui::text_input::TextInput;
use crate::ui::theme;
use crate::ui::tooltip::{TooltipView, fallback_tooltip_size, tooltip_size};

/// Dimensions are multiples of 4 logical pixels so that common Windows DPI
/// scale factors (100/125/150/175/200%) produce whole-pixel window sizes.
/// Mini is 410 wide per the v0.2 design (the 2 px difference from a multiple
/// of 4 is accepted; Windows rounds the physical size).
pub const BAR_WIDTH: f32 = 410.0;
pub const BAR_HEIGHT: f32 = 56.0;
pub const COMPACT_WIDTH: f32 = 148.0;
pub const COMPACT_HEIGHT: f32 = 40.0;
pub const PICKER_WIDTH: f32 = 410.0;
pub const SETTINGS_WIDTH: f32 = 440.0;
pub const SETTINGS_HEIGHT: f32 = 680.0;
pub const REVIEW_WIDTH: f32 = 410.0;

pub fn bar_size(mode: WidgetMode) -> (f32, f32) {
    match mode {
        WidgetMode::Mini => (BAR_WIDTH, BAR_HEIGHT),
        WidgetMode::Compact => (COMPACT_WIDTH, COMPACT_HEIGHT),
    }
}

/// Schedule a Win32 window operation after the current GPUI input/update
/// finishes. Calling SetWindowPos synchronously inside an input handler or
/// bounds observer makes Windows dispatch WM_MOVE/WM_SIZE re-entrantly, which
/// fails GPUI's mutable App borrow with "RefCell already borrowed".
pub fn schedule_window_op(
    executor: &gpui::ForegroundExecutor,
    op: impl FnOnce() + 'static,
) {
    executor.spawn(async move { op(); }).detach();
}

/// Global handle to the shared application state so views and widgets can
/// reach the controller without threading it through every callback.
pub struct AppStateGlobal(pub Entity<AppState>);
impl Global for AppStateGlobal {}

impl AppState {
    pub fn global<C: AppContext>(cx: &C) -> Entity<AppState> {
        cx.read_global(|g: &AppStateGlobal, _| g.0.clone())
    }
}

#[derive(Clone, Debug)]
pub struct SyncInfo {
    pub state: SyncState,
    pub pending: usize,
    pub uncertain: usize,
    pub message: Option<String>,
}

impl Default for SyncInfo {
    fn default() -> Self {
        Self {
            state: SyncState::Clean,
            pending: 0,
            uncertain: 0,
            message: None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub projects: Vec<Project>,
    pub tasks: Vec<Task>,
    pub loaded: bool,
    pub loading: bool,
    pub request_id: Option<u64>,
    pub last_error: Option<String>,
    pub pages_loaded: u32,
    pub total_pages: Option<u32>,
}

impl Catalog {
    pub fn task(&self, id: i64) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub fn project(&self, id: i64) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    /// Returns (leaf title, full path) for a project, walking parent links.
    pub fn project_path(&self, project_id: i64) -> (String, String) {
        let Some(project) = self.project(project_id) else {
            return (format!("项目 #{project_id}"), format!("项目 #{project_id}"));
        };
        let mut names = vec![project.title.clone()];
        let mut current = project.parent_project_id;
        let mut guard = 0;
        while let Some(parent_id) = current {
            guard += 1;
            if guard > 16 {
                break;
            }
            let Some(parent) = self.project(parent_id) else {
                break;
            };
            names.push(parent.title.clone());
            current = parent.parent_project_id;
        }
        names.reverse();
        let path = names.join(" / ");
        (project.title.clone(), path)
    }

    pub fn project_color(&self, project_id: i64) -> Option<String> {
        self.project(project_id)
            .and_then(|p| p.hex_color.clone())
            .filter(|c| !c.trim().is_empty())
    }

    pub fn task_ref(&self, task: &Task) -> TaskRef {
        let (project_title, project_path) = self.project_path(task.project_id);
        TaskRef {
            id: task.id,
            project_id: task.project_id,
            title: task.title.clone(),
            project_title,
            project_path,
            identifier: task.identifier.clone(),
            project_color: self.project_color(task.project_id),
        }
    }

    pub fn task_ref_by_id(&self, id: i64) -> Option<TaskRef> {
        self.task(id).map(|t| self.task_ref(t))
    }

    pub fn merge_tasks_page(&mut self, page: u32, tasks: Vec<Task>) {
        if page <= 1 {
            self.tasks = tasks;
        } else {
            let mut seen: HashSet<i64> = self.tasks.iter().map(|t| t.id).collect();
            for task in tasks {
                if seen.insert(task.id) {
                    self.tasks.push(task);
                }
            }
        }
        self.loaded = true;
    }

    /// True when the local cache may be missing matches for the active query.
    pub fn maybe_incomplete(&self) -> bool {
        self.loading && (self.total_pages.map(|tp| self.pages_loaded < tp).unwrap_or(true))
    }
}

#[derive(Clone, Debug)]
pub struct LocalActiveInfo {
    pub session_id: Uuid,
    pub parent_title: String,
    pub started_at_ms: i64,
    pub child_task_id: Option<i64>,
}

#[derive(Clone, Debug)]
pub struct OpenConflict {
    pub local_active: Option<LocalActiveInfo>,
    pub records: Vec<OpenRecord>,
    pub pending_switch: Option<i64>,
    pub close_request_id: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UncertainKind {
    Create(Uuid),
    Relation(Uuid),
}

#[derive(Clone, Debug)]
pub struct UncertainConflict {
    pub kind: UncertainKind,
    pub checked_not_found: bool,
    pub error: Option<String>,
    pub busy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageAction {
    RetrySync,
    Close,
    OpenSettings,
}

#[derive(Clone, Debug)]
pub struct MessageDialog {
    pub title: String,
    pub body: String,
    pub primary_label: String,
    pub action: MessageAction,
}

#[derive(Clone, Debug)]
pub enum KeepTarget {
    Local,
    Remote(OpenRecord),
}

#[derive(Clone, Debug)]
pub enum KeepChoice {
    Local,
    Remote(Uuid),
}

/// A user action that was requested while an absence decision is pending.
/// The review card reopens with this intent; it is executed only after the
/// user resolves the interval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingIntent {
    Play,
    Stop,
    SwitchTask(i64),
}

impl PendingIntent {
    pub fn label(&self) -> &'static str {
        match self {
            PendingIntent::Play => "处理后继续计时",
            PendingIntent::Stop => "处理后停止本轮",
            PendingIntent::SwitchTask(_) => "处理后切换任务",
        }
    }
}

#[derive(Default)]
pub struct Windows {
    pub bar: Option<AnyWindowHandle>,
    pub picker: Option<AnyWindowHandle>,
    pub menu: Option<AnyWindowHandle>,
    pub settings: Option<AnyWindowHandle>,
    pub dialog: Option<AnyWindowHandle>,
    pub review: Option<AnyWindowHandle>,
    pub tooltip: Option<AnyWindowHandle>,
    pub tooltip_hwnd: Option<isize>,
    /// Raw HWND of the bar window, stored at creation time because a window
    /// cannot be re-entered to read its HWND while its own event is dispatched.
    pub bar_hwnd: Option<isize>,
    pub menu_hwnd: Option<isize>,
    pub review_hwnd: Option<isize>,
    pub menu_local_point: Option<(f32, f32)>,
    pub menu_size: Option<(f32, f32)>,
}

pub struct AppEnv {
    pub config_path: PathBuf,
    pub data_dir: PathBuf,
    pub credentials: Arc<dyn CredentialStore>,
}

impl AppEnv {
    pub fn system() -> Self {
        Self {
            config_path: default_config_path(),
            data_dir: default_data_dir(),
            credentials: platform::system_credential_store(),
        }
    }
}

pub struct AppState {
    pub me: WeakEntity<AppState>,
    pub timer: Timer,
    pub config: AppConfig,
    pub config_path: PathBuf,
    pub data_dir: PathBuf,
    pub credentials: Arc<dyn CredentialStore>,
    pub journal: Option<Arc<Mutex<Journal>>>,
    pub worker: Option<WorkerHandle>,
    pub token: Option<SecretString>,
    pub configured: bool,
    pub active_instance_id: Option<String>,
    pub sync: SyncInfo,
    pub catalog: Catalog,
    pub picker_open: bool,
    pub picker_focus_grace: u8,
    pub windows: Windows,
    pub next_request_id: u64,
    pub connection_results: HashMap<u64, ConnectionReport>,
    pub open_conflict: Option<OpenConflict>,
    pub pending_keep: Option<KeepTarget>,
    pub uncertain: Option<UncertainConflict>,
    pub parked_uncertain: Option<UncertainConflict>,
    pub message_dialog: Option<MessageDialog>,
    pub exit_dialog_open: bool,
    pub exit_hold_enabled: bool,
    pub notice: Option<String>,
    pub menu_open_for: Option<AnyWindowHandle>,
    pub pending_switch: Option<i64>,
    pub latest_active_check: Option<u64>,
    pub startup_complete: bool,
    pub active_instance_loaded: bool,

    // ----- v0.2: resident bar mode and idle review ------------------------
    pub widget_mode: WidgetMode,
    pub bar_bounds: Option<(f32, f32, f32, f32)>,
    pub review_open: bool,
    pub review_auto_shown: bool,
    pub review_continue_after: bool,
    pub review_decision_version: u32,
    pub review_seen_active: bool,
    pub review_initial_fg: Option<Option<isize>>,
    pub pending_intent: Option<PendingIntent>,
    pub pending_continue: Option<i64>,
    pub continue_prompt_pending: bool,
    pub picker_hwnd: Option<isize>,
    pub tooltip_view: Option<Entity<TooltipView>>,
    pub tooltip_show_generation: u64,
    pub tooltip_visible: bool,
    pub manual_review: bool,
    pub session_locked: bool,
    pub session_suspended: bool,
    pub session_monitor: Option<SessionMonitor>,
    pub idle_sample: Option<IdleSample>,
    pub idle_task_running: bool,
}

fn journal_path(data_dir: &Path, instance_id: &str) -> PathBuf {
    data_dir.join("instances").join(instance_id).join("journal.sqlite3")
}

pub fn open_journal_at(data_dir: &Path, instance_id: &str) -> Result<Arc<Mutex<Journal>>, String> {
    let journal = Journal::open(&journal_path(data_dir, instance_id)).map_err(|e| e.to_string())?;
    Ok(Arc::new(Mutex::new(journal)))
}

fn load_catalog_cache(journal: &Arc<Mutex<Journal>>) -> Catalog {
    let guard = journal.lock().unwrap_or_else(|p| p.into_inner());
    let projects = guard.load_projects_cache().unwrap_or_default();
    let tasks = guard.load_tasks_cache().unwrap_or_default();
    Catalog {
        loaded: !projects.is_empty() || !tasks.is_empty(),
        projects,
        tasks,
        ..Default::default()
    }
}

impl AppState {
    pub fn new(cx: &mut Context<Self>, env: AppEnv) -> Self {
        let me = cx.entity().downgrade();
        let (config, config_warning) = AppConfig::load_lenient(&env.config_path);
        theme::apply_mode(config.appearance.theme);
        let mut notice = config_warning.map(|w| format!("配置文件读取失败，已备份原文件并使用默认配置：{w}"));
        let active_instance_id = config.active_instance.clone();
        let active_instance = active_instance_id
            .as_ref()
            .and_then(|id| config.instances.get(id).cloned());

        let mut token: Option<SecretString> = None;
        if let Some(inst) = &active_instance {
            match env.credentials.read(&inst.credential_ref) {
                Ok(Some(secret)) if !secret.trim().is_empty() => token = Some(SecretString::new(secret)),
                Ok(_) => {}
                Err(err) => notice = Some(format!("读取 Windows 凭据失败：{err}")),
            }
        }

        let now = platform::now();
        let mut journal: Option<Arc<Mutex<Journal>>> = None;
        let mut catalog = Catalog::default();
        let mut timer = Timer::new();
        if let Some(inst) = &active_instance {
            match open_journal_at(&env.data_dir, &inst.instance_id) {
                Ok(arc) => {
                    catalog = load_catalog_cache(&arc);
                    let snapshot = arc
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .load_timer_snapshot()
                        .ok()
                        .flatten();
                    if let Some(snapshot) = snapshot {
                        timer = Timer::from_snapshot(&snapshot, now);
                    }
                    journal = Some(arc);
                }
                Err(err) => {
                    notice = Some(format!("打开本地日志失败：{err}"));
                }
            }
        }
        // The background worker also serves the read-only connection test in
        // the settings window before the first instance has been configured.
        // Give it a harmless placeholder journal until a real instance is saved.
        if journal.is_none() {
            if let Ok(arc) = open_journal_at(&env.data_dir, "unconfigured") {
                journal = Some(arc);
            }
        }
        if timer.parent().is_none() && timer.selected_id().is_none() {
            if let Some(last) = active_instance.as_ref().and_then(|i| i.last_selected) {
                if let Some(task_ref) = catalog.task_ref_by_id(last) {
                    let _ = timer.handle(Action::Select(last), now, Some(task_ref));
                }
            }
        }

        let widget_mode = config.window.mode;
        let mut review_decision_version = 0u32;
        let mut manual_review = false;
        let mut continue_prompt_pending = false;
        if let Some(info) = timer.review() {
            if let Some(j) = journal.as_ref() {
                if let Ok(Some(rec)) = j
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .load_review(info.segment)
                {
                    review_decision_version = rec.decision_version;
                }
            }
            // A restart while still Away cannot confirm the return time.
            manual_review = info.returned_at_ms.is_none();
        }
        if let Some(j) = journal.as_ref() {
            if let Ok(Some(rec)) = j
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .load_unsettled_review()
            {
                continue_prompt_pending = rec.continue_after;
            }
        }

        let configured = active_instance.is_some() && token.is_some();
        let worker = journal.as_ref().map(|j| spawn_worker(j.clone()));
        if let Some(w) = &worker {
            let rx = w.events.clone();
            cx.spawn(async move |this, cx| {
                while let Ok(event) = rx.recv().await {
                    let alive = this
                        .update(cx, |state, cx| {
                            state.on_worker_event(event, cx);
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
            })
            .detach();
        }

        Self {
            me,
            timer,
            config,
            config_path: env.config_path,
            data_dir: env.data_dir,
            credentials: env.credentials,
            journal,
            worker,
            token,
            configured,
            active_instance_id,
            sync: SyncInfo::default(),
            catalog,
            picker_open: false,
            picker_focus_grace: 0,
            windows: Windows::default(),
            next_request_id: 1,
            connection_results: HashMap::new(),
            open_conflict: None,
            pending_keep: None,
            uncertain: None,
            parked_uncertain: None,
            message_dialog: None,
            exit_dialog_open: false,
            exit_hold_enabled: false,
            notice,
            menu_open_for: None,
            pending_switch: None,
            latest_active_check: None,
            startup_complete: false,
            active_instance_loaded: false,
            widget_mode,
            bar_bounds: None,
            review_open: false,
            review_auto_shown: false,
            review_continue_after: false,
            review_decision_version,
            review_seen_active: false,
            review_initial_fg: None,
            pending_intent: None,
            pending_continue: None,
            continue_prompt_pending,
            picker_hwnd: None,
            tooltip_view: None,
            tooltip_show_generation: 0,
            tooltip_visible: false,
            manual_review,
            session_locked: false,
            session_suspended: false,
            session_monitor: None,
            idle_sample: None,
            idle_task_running: false,
        }
    }

    pub fn next_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1);
        id
    }

    pub fn active_instance(&self) -> Option<&crate::storage::config::InstanceConfig> {
        self.active_instance_id
            .as_ref()
            .and_then(|id| self.config.instances.get(id))
    }

    // -----------------------------------------------------------------
    // Startup and runtime configuration
    // -----------------------------------------------------------------

    pub fn start(&mut self, cx: &mut Context<AppState>) {
        self.open_bar(cx);
        self.start_session_monitor(cx);
        self.start_idle_sampler(cx);
        self.start_theme_watcher(cx);
        if self.configured {
            self.activate_runtime(cx);
            self.startup_complete = true;
            self.request_catalog_refresh(cx);
        } else {
            self.startup_complete = true;
            self.open_settings(cx);
        }
        self.recover_pending_review(cx);
    }

    fn start_session_monitor(&mut self, cx: &mut Context<AppState>) {
        if self.session_monitor.is_some() {
            return;
        }
        let (tx, rx) = async_channel::unbounded::<SessionEvent>();
        let Some(monitor) = SessionMonitor::start(tx) else {
            log::warn!("session monitor unavailable");
            return;
        };
        self.session_monitor = Some(monitor);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let alive = this
                    .update(cx, |state, cx| state.on_session_event(event, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn start_theme_watcher(&mut self, cx: &mut Context<AppState>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                let alive = this
                    .update(cx, |state, cx| {
                        if state.config.appearance.theme == ThemeMode::System {
                            let light = platform::system_uses_light_theme();
                            if light != theme::is_light() {
                                theme::set_light(light);
                                cx.refresh_windows();
                            }
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn start_idle_sampler(&mut self, cx: &mut Context<AppState>) {
        if self.idle_task_running {
            return;
        }
        self.idle_task_running = true;
        cx.spawn(async move |this, cx| {
            loop {
                let delay = this
                    .update(cx, |state, _| state.idle_sample_delay())
                    .unwrap_or(std::time::Duration::from_secs(10));
                cx.background_executor().timer(delay).await;
                let alive = this
                    .update(cx, |state, cx| {
                        state.sample_idle(cx);
                        state.poll_review_foreground(cx);
                        state.poll_tooltip(cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn idle_sample_delay(&self) -> std::time::Duration {
        if self.tooltip_visible {
            std::time::Duration::from_millis(100)
        } else if self.review_open {
            std::time::Duration::from_millis(400)
        } else if self.timer.is_away() {
            std::time::Duration::from_secs(2)
        } else {
            std::time::Duration::from_secs(10)
        }
    }

    /// On restart, first restore the local draft, then reconcile the remote
    /// state. A still-Away interval tries the current last-input time; if it
    /// cannot confirm a return, the user must verify the range manually.
    fn recover_pending_review(&mut self, cx: &mut Context<AppState>) {
        if self.manual_review && self.timer.is_away() {
            let sample = sample_idle();
            if let Some(last_input) = sample.last_input_ms() {
                if let Some(info) = self.timer.review() {
                    if last_input > info.away_start_ms {
                        self.manual_review = false;
                        self.enter_review(last_input, cx);
                        return;
                    }
                }
            }
            self.show_message(
                "需要核对离开时间",
                "上次退出时仍处于离开状态，无法确认返回时间。请点击常驻条时钟，核对时间范围后再提交。",
                "知道了",
                MessageAction::Close,
                cx,
            );
            return;
        }
        if self.timer.is_review() {
            self.show_review_card(true, cx);
        }
    }

    fn build_connection(&self) -> Option<InstanceConnection> {
        let inst = self.active_instance()?;
        let token = self.token.clone()?;
        Some(InstanceConnection {
            instance_id: inst.instance_id.clone(),
            api_url: inst.api_url.clone(),
            allow_loopback_http: inst.allow_loopback_http,
            owner_id: inst.owner_id.clone(),
            token,
        })
    }

    /// Send the active instance connection to the worker, check for open
    /// segments and start draining pending operations.
    fn activate_runtime(&mut self, cx: &mut Context<AppState>) {
        let conn = self.build_connection();
        let journal = self.journal.clone();
        let (Some(conn), Some(journal)) = (conn, journal) else {
            return;
        };
        if let Some(worker) = &self.worker {
            worker.send(WorkerCommand::Configure {
                conn: Some(conn),
                journal,
            });
        }
        self.send_check_active(CheckPurpose::Startup, cx);
        if let Some(worker) = &self.worker {
            worker.send(WorkerCommand::Retry);
        }
    }

    // -----------------------------------------------------------------
    // Bar window
    // -----------------------------------------------------------------

    fn initial_bar_position(&self) -> (f32, f32) {
        let (width, _height) = bar_size(self.widget_mode);
        if self.config.window.remember_position {
            if let (Some(x), Some(y)) = (self.config.window.x, self.config.window.y) {
                return (x, y);
            }
        }
        if let Some(work) = platform::primary_work_area() {
            let scale = work.scale.max(0.5);
            let right = work.right as f32 / scale;
            let top = work.top as f32 / scale;
            let x = (right - width - 24.0).max(work.left as f32 / scale);
            return (x, top + 24.0);
        }
        (120.0, 120.0)
    }

    pub fn open_bar(&mut self, cx: &mut Context<AppState>) {
        if self.windows.bar.is_some() {
            return;
        }
        let (x, y) = self.initial_bar_position();
        let (width, height) = bar_size(self.widget_mode);
        self.bar_bounds = Some((x, y, width, height));
        let bounds = Bounds::new(point(px(x), px(y)), size(px(width), px(height)));
        let state = self.me.upgrade().expect("app state alive");
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Focus Widget".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            focus: false,
            show: true,
            kind: WindowKind::Normal,
            is_resizable: false,
            is_minimizable: false,
            is_movable: true,
            ..Default::default()
        };
        let topmost = self.config.window.always_on_top;
        cx.open_window(options, move |window, cx| {
            let handle = window.window_handle();
            let hwnd = platform::hwnd_of(window);
            state.update(cx, |s, _| {
                s.windows.bar = Some(handle);
                s.windows.bar_hwnd = hwnd;
            });
            window.set_window_title("Focus Widget");
            if let Some(hwnd) = platform::hwnd_of(window) {
                schedule_window_op(cx.foreground_executor(), move || {
                    platform::set_topmost(hwnd, topmost);
                    platform::clamp_window_to_work_area(hwnd);
                });
            }
            cx.new(|cx| BarView::new(state.clone(), window, cx))
        })
        .detach_and_log_err(cx);
    }

    pub fn apply_topmost(&mut self, cx: &mut Context<AppState>) {
        let topmost = self.config.window.always_on_top;
        let mut hwnds = Vec::new();
        for handle in [self.windows.bar, self.windows.settings, self.windows.review]
            .into_iter()
            .flatten()
        {
            let _ = handle.update(cx, |_, window, _| {
                if let Some(hwnd) = platform::hwnd_of(window) {
                    hwnds.push(hwnd);
                }
            });
        }
        for hwnd in hwnds {
            schedule_window_op(cx.foreground_executor(), move || {
                platform::set_topmost(hwnd, topmost);
            });
        }
    }

    pub fn set_always_on_top(&mut self, value: bool, cx: &mut Context<AppState>) {
        if self.config.window.always_on_top == value {
            return;
        }
        self.config.window.always_on_top = value;
        self.save_config_quietly();
        self.apply_topmost(cx);
        cx.notify();
    }

    pub fn set_remember_position(&mut self, value: bool, cx: &mut Context<AppState>) {
        self.config.window.remember_position = value;
        self.save_config_quietly();
        cx.notify();
    }

    /// Called by the bar's bounds observer whenever the window moves/resizes.
    pub fn on_bar_bounds_changed(&mut self, bounds: &Bounds<Pixels>, cx: &mut Context<AppState>) {
        // Moving the bar (native drag) must never leave a hover tooltip open;
        // cancel any delayed show and hide the bubble as soon as bounds move.
        self.hide_tooltip(cx);
        // Clamp back into the monitor work area, but never call SetWindowPos
        // synchronously: we are inside GPUI's bounds update, and a re-entrant
        // WM_MOVE/WM_SIZE would fail the mutable App borrow.
        if let Some(hwnd) = self.windows.bar_hwnd {
            if let (Some((left, top, right, bottom)), Some(work)) = (
                platform::window_physical_rect(hwnd),
                platform::work_area_for_hwnd(hwnd),
            ) {
                if left < work.left || top < work.top || right > work.right || bottom > work.bottom
                {
                    schedule_window_op(cx.foreground_executor(), move || {
                        platform::clamp_window_to_work_area(hwnd);
                    });
                }
            }
        }
        let x = f32::from(bounds.origin.x);
        let y = f32::from(bounds.origin.y);
        let w = f32::from(bounds.size.width);
        let h = f32::from(bounds.size.height);
        self.bar_bounds = Some((x, y, w, h));
        if !self.config.window.remember_position {
            return;
        }
        let prefs = &mut self.config.window;
        if prefs.x == Some(x) && prefs.y == Some(y) && prefs.width == Some(w) && prefs.height == Some(h)
        {
            return;
        }
        prefs.x = Some(x);
        prefs.y = Some(y);
        prefs.width = Some(w);
        prefs.height = Some(h);
        self.save_config_quietly();
    }

    /// Switch Mini/Compact. This only changes the layout: no timer command is
    /// dispatched and nothing is written to Vikunja. The new position keeps
    /// the distance to the nearest horizontal and vertical screen edges.
    pub fn toggle_widget_mode(&mut self, cx: &mut Context<AppState>) {
        if self.picker_open {
            self.close_picker(cx);
        }
        let Some(hwnd) = self.windows.bar_hwnd else {
            return;
        };
        let Some((bx, by, bw, bh)) = self.bar_bounds else {
            return;
        };
        let Some(work) = platform::work_area_for_hwnd(hwnd) else {
            return;
        };
        let scale = work.scale.max(0.5);
        let new_mode = match self.widget_mode {
            WidgetMode::Mini => WidgetMode::Compact,
            WidgetMode::Compact => WidgetMode::Mini,
        };
        let (new_w, new_h) = bar_size(new_mode);
        let wl = work.left as f32 / scale;
        let wt = work.top as f32 / scale;
        let wr = work.right as f32 / scale;
        let wb = work.bottom as f32 / scale;
        let dist_left = bx - wl;
        let dist_right = wr - (bx + bw);
        let dist_top = by - wt;
        let dist_bottom = wb - (by + bh);
        let mut new_x = if dist_left <= dist_right {
            bx
        } else {
            bx + bw - new_w
        };
        let mut new_y = if dist_top <= dist_bottom {
            by
        } else {
            by + bh - new_h
        };
        new_x = new_x.clamp(wl, (wr - new_w).max(wl));
        new_y = new_y.clamp(wt, (wb - new_h).max(wt));
        schedule_window_op(cx.foreground_executor(), move || {
            platform::move_resize_window_logical(hwnd, new_x, new_y, new_w, new_h, scale);
        });
        self.widget_mode = new_mode;
        self.bar_bounds = Some((new_x, new_y, new_w, new_h));
        self.config.window.mode = new_mode;
        self.config.window.x = Some(new_x);
        self.config.window.y = Some(new_y);
        self.config.window.width = Some(new_w);
        self.config.window.height = Some(new_h);
        self.save_config_quietly();
        self.hide_tooltip(cx);
        self.reposition_popups(cx);
        cx.notify();
    }

    /// Reposition popups that are anchored to the bar after a mode switch.
    fn reposition_popups(&mut self, cx: &mut Context<AppState>) {
        if self.picker_open {
            let height = crate::ui::picker::estimate_height(self, "");
            if let (Some(picker_hwnd), Some(bar_hwnd)) =
                (self.picker_hwnd, self.windows.bar_hwnd)
            {
                schedule_window_op(cx.foreground_executor(), move || {
                    if let Some(place) =
                        platform::place_popup_vertical(bar_hwnd, PICKER_WIDTH, height, 6.0)
                    {
                        platform::move_resize_window_logical(
                            picker_hwnd,
                            place.x,
                            place.y,
                            PICKER_WIDTH,
                            height,
                            place.scale,
                        );
                    }
                });
            }
            cx.notify();
        }
        if let (Some(menu_hwnd), Some(bar_hwnd)) =
            (self.windows.menu_hwnd, self.windows.bar_hwnd)
        {
            if let (Some((lx, ly)), Some((width, height))) =
                (self.windows.menu_local_point, self.windows.menu_size)
            {
                schedule_window_op(cx.foreground_executor(), move || {
                    if let Some(place) =
                        platform::place_popup_at_local_point(bar_hwnd, lx, ly, width, height)
                    {
                        platform::move_resize_window_logical(
                            menu_hwnd,
                            place.x,
                            place.y,
                            width,
                            height,
                            place.scale,
                        );
                    }
                });
            }
        }
        if self.review_open {
            self.reposition_review(cx);
        }
    }

    fn reposition_review(&mut self, cx: &mut Context<AppState>) {
        let Some(hwnd) = self.windows.review_hwnd else {
            return;
        };
        let Some(bar_hwnd) = self.windows.bar_hwnd else {
            return;
        };
        let height = self.review_height();
        schedule_window_op(cx.foreground_executor(), move || {
            if let Some(place) = platform::place_review_card(bar_hwnd, REVIEW_WIDTH, height, 8.0) {
                platform::move_resize_window_logical(
                    hwnd,
                    place.x,
                    place.y,
                    REVIEW_WIDTH,
                    height,
                    place.scale,
                );
            }
        });
        cx.notify();
    }

    pub fn review_height(&self) -> f32 {
        let mut height = 284.0;
        if self.manual_review {
            height += 58.0;
        }
        if self.pending_intent.is_some() {
            height += 58.0;
        }
        height
    }

    pub fn save_config_quietly(&mut self) {
        if let Err(err) = self.config.save_atomic(&self.config_path) {
            log::warn!("failed to save config: {err}");
            self.notice = Some(format!("保存配置失败：{err}"));
        }
    }

    /// Triggered from the bar's activation observer (window regained focus).
    pub fn on_bar_activated(&mut self, cx: &mut Context<AppState>) {
        if !self.configured || !self.startup_complete {
            return;
        }
        if self.pending_switch.is_some() || self.latest_active_check.is_some() || self.open_conflict.is_some() {
            return;
        }
        self.send_check_active(CheckPurpose::FocusGained, cx);
    }

    // -----------------------------------------------------------------
    // Request / check helpers
    // -----------------------------------------------------------------

    pub fn send_check_active(&mut self, purpose: CheckPurpose, _cx: &mut Context<AppState>) {
        if !self.configured {
            return;
        }
        let request_id = self.next_id();
        self.latest_active_check = Some(request_id);
        let local_active_session = self.timer.active_segment_id();
        if let Some(worker) = &self.worker {
            worker.send(WorkerCommand::CheckActive {
                request_id,
                purpose,
                local_active_session,
            });
        }
    }

    pub fn request_catalog_refresh(&mut self, _cx: &mut Context<AppState>) {
        if !self.configured {
            return;
        }
        let request_id = self.next_id();
        self.catalog.request_id = Some(request_id);
        self.catalog.loading = true;
        self.catalog.last_error = None;
        self.catalog.pages_loaded = 0;
        self.catalog.total_pages = None;
        if let Some(worker) = &self.worker {
            worker.send(WorkerCommand::RefreshCatalog { request_id });
        }
    }

    // -----------------------------------------------------------------
    // Picker window
    // -----------------------------------------------------------------

    pub fn open_picker(&mut self, cx: &mut Context<AppState>) {
        if !self.configured {
            self.open_settings(cx);
            return;
        }
        if self.picker_open || self.windows.picker.is_some() {
            return;
        }
        let Some(_bar_handle) = self.windows.bar else { return };
        let bar_hwnd = self.windows.bar_hwnd;
        let height = crate::ui::picker::estimate_height(self, "");
        let placement = bar_hwnd.and_then(|hwnd| {
            platform::place_popup_vertical(hwnd, PICKER_WIDTH, height, 6.0)
        });
        let (x, y) = placement
            .map(|p| (p.x, p.y))
            .unwrap_or((120.0, 120.0));
        let bounds = Bounds::new(point(px(x), px(y)), size(px(PICKER_WIDTH), px(height)));
        let state = self.me.upgrade().expect("app state alive");
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| {
            let handle = window.window_handle();
            let hwnd = platform::hwnd_of(window);
            state.update(cx, |s, _| {
                s.windows.picker = Some(handle);
                s.picker_hwnd = hwnd;
            });
            window.activate_window();
            cx.new(|cx| PickerView::new(state.clone(), window, cx))
        })
        .detach_and_log_err(cx);
        self.picker_open = true;
        self.picker_focus_grace = 5;
        self.spawn_picker_focus_monitor(cx);
        self.request_catalog_refresh(cx);
    }

    pub fn close_picker(&mut self, cx: &mut Context<AppState>) {
        let was_open = self.picker_open;
        self.picker_open = false;
        self.picker_focus_grace = 0;
        self.picker_hwnd = None;
        if let Some(handle) = self.windows.picker.take() {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
        if was_open {
            cx.notify();
        }
    }

    pub fn toggle_picker(&mut self, cx: &mut Context<AppState>) {
        if self.picker_open {
            self.close_picker(cx);
        } else {
            self.open_picker(cx);
        }
    }

    /// Close the task picker when it loses foreground focus or another app UI
    /// element (bar/settings/other application) is clicked. GPUI activation
    /// observers can miss activation that completed before the observer was
    /// installed, so check the real foreground window.
    fn spawn_picker_focus_monitor(&mut self, cx: &mut Context<AppState>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let keep = this
                    .update(cx, |state, cx| {
                        if !state.picker_open {
                            return false;
                        }
                        let Some(picker_hwnd) = state.picker_hwnd else {
                            return true;
                        };
                        let Some(foreground) = platform::foreground_window() else {
                            return true;
                        };
                        if foreground == picker_hwnd {
                            state.picker_focus_grace = 0;
                            return true;
                        }
                        if state.menu_open_for == state.windows.picker {
                            if let Some(menu_hwnd) = state.windows.menu_hwnd {
                                if foreground == menu_hwnd {
                                    return true;
                                }
                            }
                        }
                        if state.picker_focus_grace > 0 {
                            state.picker_focus_grace -= 1;
                            return true;
                        }
                        state.close_picker(cx);
                        false
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    // -----------------------------------------------------------------
    // Settings window (singleton)
    // -----------------------------------------------------------------

    pub fn open_settings(&mut self, cx: &mut Context<AppState>) {
        if let Some(handle) = self.windows.settings {
            let alive = handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok();
            if alive {
                return;
            }
            self.windows.settings = None;
        }
        let bar_hwnd = self.windows.bar_hwnd;
        let placement = bar_hwnd.and_then(|hwnd| {
            platform::place_popup_vertical(hwnd, SETTINGS_WIDTH, SETTINGS_HEIGHT, 12.0)
        });
        let (x, y) = placement.map(|p| (p.x, p.y)).unwrap_or((200.0, 120.0));
        let bounds = Bounds::new(
            point(px(x), px(y)),
            size(px(SETTINGS_WIDTH), px(SETTINGS_HEIGHT)),
        );
        let state = self.me.upgrade().expect("app state alive");
        // The settings page keeps the system title bar.
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            is_resizable: false,
            is_minimizable: false,
            is_movable: true,
            ..Default::default()
        };
        let topmost = self.config.window.always_on_top;
        cx.open_window(options, move |window, cx| {
            let handle = window.window_handle();
            state.update(cx, |s, _| s.windows.settings = Some(handle));
            window.set_window_title("设置 - Focus Widget");
            if let Some(hwnd) = platform::hwnd_of(window) {
                schedule_window_op(cx.foreground_executor(), move || {
                    platform::set_topmost(hwnd, topmost);
                    platform::clamp_window_to_work_area(hwnd);
                });
            }
            window.activate_window();
            cx.new(|cx| SettingsView::new(state.clone(), window, cx))
        })
        .detach_and_log_err(cx);
    }

    pub fn on_settings_closed(&mut self, cx: &mut Context<AppState>) {
        self.windows.settings = None;
        cx.notify();
    }

    // -----------------------------------------------------------------
    // Menus
    // -----------------------------------------------------------------

    pub fn open_bar_menu(&mut self, local_x: f32, local_y: f32, cx: &mut Context<AppState>) {
        self.close_picker(cx);
        let Some(bar_handle) = self.windows.bar else { return };
        let bar_hwnd = self.windows.bar_hwnd;
        let items = self.build_bar_menu_items(cx);
        let width = 228.0;
        let height = crate::ui::menu::menu_height(&items);
        let placement = bar_hwnd.and_then(|hwnd| {
            platform::place_popup_at_local_point(hwnd, local_x, local_y, width, height)
        });
        let (x, y) = placement.map(|p| (p.x, p.y)).unwrap_or((local_x, local_y));
        self.windows.menu_local_point = Some((local_x, local_y));
        self.open_menu_window(items, Some(bar_handle), x, y, width, height, cx);
    }

    fn build_bar_menu_items(&mut self, _cx: &mut Context<AppState>) -> Vec<MenuAction> {
        let state = self.me.upgrade().expect("app state alive");
        let topmost = self.config.window.always_on_top;
        let has_parent = self.timer.parent().is_some();
        let configured = self.configured;
        let pending_review = self.timer.is_away_or_review();
        let mut items: Vec<MenuAction> = Vec::new();

        if pending_review {
            let s = state.clone();
            items.push(MenuAction {
                label: "处理空闲时间…".into(),
                shortcut: None,
                icon: Some(icons::CLOCK),
                checked: false,
                disabled: false,
                danger: false,
                separator_before: false,
                on_click: Box::new(move |_window, cx| {
                    let _ = s.update(cx, |app, cx| app.show_review_card(false, cx));
                }),
            });
        }
        {
            let s = state.clone();
            items.push(MenuAction {
                label: "选择任务…".into(),
                shortcut: Some("Ctrl + K".into()),
                icon: Some(icons::SEARCH),
                checked: false,
                disabled: !configured,
                danger: false,
                separator_before: false,
                on_click: Box::new(move |_window, cx| {
                    let _ = s.update(cx, |app, cx| app.open_picker(cx));
                }),
            });
        }
        {
            let s = state.clone();
            items.push(MenuAction {
                label: "结束本轮计时".into(),
                shortcut: None,
                icon: Some(icons::STOP),
                checked: false,
                disabled: self.timer.is_idle(),
                danger: false,
                separator_before: false,
                on_click: Box::new(move |_window, cx| {
                    let _ = s.update(cx, |app, cx| app.stop(cx));
                }),
            });
        }
        {
            let s = state.clone();
            items.push(MenuAction {
                label: "始终置顶".into(),
                shortcut: None,
                icon: None,
                checked: topmost,
                disabled: false,
                danger: false,
                separator_before: false,
                on_click: Box::new(move |_window, cx| {
                    let _ = s.update(cx, |app, cx| {
                        let next = !app.config.window.always_on_top;
                        app.set_always_on_top(next, cx);
                    });
                }),
            });
        }
        {
            let s = state.clone();
            items.push(MenuAction {
                label: "在 Vikunja 中打开".into(),
                shortcut: None,
                icon: Some(icons::EXTERNAL),
                checked: false,
                disabled: !has_parent || !configured,
                danger: false,
                separator_before: false,
                on_click: Box::new(move |_window, cx| {
                    let _ = s.update(cx, |app, _| app.open_selected_in_browser());
                }),
            });
        }
        {
            let s = state.clone();
            items.push(MenuAction {
                label: "设置…".into(),
                shortcut: Some("Ctrl + ,".into()),
                icon: Some(icons::SETTINGS),
                checked: false,
                disabled: false,
                danger: false,
                separator_before: false,
                on_click: Box::new(move |_window, cx| {
                    let _ = s.update(cx, |app, cx| app.open_settings(cx));
                }),
            });
        }
        {
            let s = state.clone();
            items.push(MenuAction {
                label: "退出…".into(),
                shortcut: None,
                icon: Some(icons::LOGOUT),
                checked: false,
                disabled: false,
                danger: false,
                separator_before: true,
                on_click: Box::new(move |_window, cx| {
                    let _ = s.update(cx, |app, cx| app.request_exit(cx));
                }),
            });
        }
        items
    }

    pub fn open_selected_in_browser(&mut self) {
        let (Some(parent), Some(inst)) = (self.timer.parent().cloned(), self.active_instance().cloned()) else {
            return;
        };
        let Ok(api_url) = normalize_api_url(&inst.api_url, inst.allow_loopback_http) else {
            return;
        };
        let url = task_web_url(&api_url, parent.id);
        if !platform::open_url(&url) {
            self.notice = Some(format!("无法打开浏览器：{url}"));
        }
    }

    pub fn open_text_menu(
        &mut self,
        input: Entity<TextInput>,
        owner_window: AnyWindowHandle,
        owner_hwnd: Option<isize>,
        position: Point<Pixels>,
        cx: &mut Context<AppState>,
    ) {
        let has_selection = input.read(cx).has_selection();
        let mut items: Vec<MenuAction> = Vec::new();
        let make_action = |input: Entity<TextInput>,
                           owner: AnyWindowHandle,
                           f: fn(&mut TextInput, &mut Window, &mut Context<TextInput>),
                           label: &str,
                           disabled: bool|
         -> MenuAction {
            MenuAction {
                label: label.to_string(),
                shortcut: None,
                icon: None,
                checked: false,
                disabled,
                danger: false,
                separator_before: false,
                on_click: Box::new(move |_window, cx| {
                    let _ = owner.update(cx, |_, window, cx| {
                        let _ = input.update(cx, |inp, cx| f(inp, window, cx));
                    });
                }),
            }
        };
        items.push(make_action(input.clone(), owner_window, |i, w, cx| i.menu_cut(w, cx), "剪切", !has_selection));
        items.push(make_action(input.clone(), owner_window, |i, w, cx| i.menu_copy(w, cx), "复制", !has_selection));
        items.push(make_action(input.clone(), owner_window, |i, w, cx| i.menu_paste(w, cx), "粘贴", false));
        let mut select_all = make_action(input.clone(), owner_window, |i, w, cx| i.menu_select_all(w, cx), "全选", false);
        select_all.separator_before = true;
        items.push(select_all);

        let width = 176.0;
        let height = crate::ui::menu::menu_height(&items);
        let placement = owner_hwnd.and_then(|hwnd| {
            platform::place_popup_at_local_point(
                hwnd,
                position.x.as_f32(),
                position.y.as_f32(),
                width,
                height,
            )
        });
        let (x, y) = placement
            .map(|p| (p.x, p.y))
            .unwrap_or((position.x.as_f32(), position.y.as_f32()));
        self.open_menu_window(items, Some(owner_window), x, y, width, height, cx);
    }

    pub fn open_menu_window(
        &mut self,
        items: Vec<MenuAction>,
        owner: Option<AnyWindowHandle>,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        cx: &mut Context<AppState>,
    ) {
        if let Some(old) = self.windows.menu.take() {
            cx.defer(move |cx| {
                let _ = old.update(cx, |_, window, _| window.remove_window());
            });
        }
        self.windows.menu_hwnd = None;
        self.windows.menu_local_point = None;
        self.windows.menu_size = Some((width, height));
        let bounds = Bounds::new(point(px(x), px(y)), size(px(width), px(height)));
        let state = self.me.upgrade().expect("app state alive");
        self.menu_open_for = owner;
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| {
            let handle = window.window_handle();
            let hwnd = platform::hwnd_of(window);
            state.update(cx, |s, _| {
                s.windows.menu = Some(handle);
                s.windows.menu_hwnd = hwnd;
            });
            window.activate_window();
            cx.new(|cx| MenuView::new(state.clone(), items, window, cx))
        })
        .detach_and_log_err(cx);
    }

    pub fn on_menu_closed(&mut self, owner: Option<AnyWindowHandle>, cx: &mut Context<AppState>) {
        self.windows.menu = None;
        self.windows.menu_hwnd = None;
        self.windows.menu_local_point = None;
        self.windows.menu_size = None;
        self.menu_open_for = None;
        // Return focus to the picker or settings window that owned the menu.
        if let Some(owner) = owner {
            let refocus_picker = self.windows.picker == Some(owner) && self.picker_open;
            let should_refocus = refocus_picker || self.windows.settings == Some(owner);
            if should_refocus {
                let _ = owner.update(cx, |_, window, _| window.activate_window());
            }
            if refocus_picker {
                self.picker_focus_grace = 3;
            }
        }
        cx.notify();
    }

    pub fn close_menu(&mut self, cx: &mut Context<AppState>) {
        if let Some(handle) = self.windows.menu.take() {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
        self.menu_open_for = None;
    }

    // -----------------------------------------------------------------
    // Hover tooltip bubble
    // -----------------------------------------------------------------

    /// Schedule the bar hover tooltip after a short delay. If the pointer
    /// leaves before the delay elapses, the generation check cancels it.
    pub fn schedule_bar_tooltip(
        &mut self,
        lines: Vec<(String, u32)>,
        local_x: f32,
        local_y: f32,
        cx: &mut Context<AppState>,
    ) {
        self.tooltip_show_generation = self.tooltip_show_generation.wrapping_add(1);
        let generation = self.tooltip_show_generation;
        if lines.is_empty() {
            self.hide_tooltip(cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            let _ = this.update(cx, |state, cx| {
                if state.tooltip_show_generation == generation {
                    state.show_bar_tooltip_now(lines, local_x, local_y, cx);
                }
            });
        })
        .detach();
    }

    /// Tooltip windows are reused instead of created/destroyed on every
    /// hover, avoiding GPUI "handling hover status change: window not found"
    /// errors from callbacks queued against destroyed popup windows.
    fn show_bar_tooltip_now(
        &mut self,
        lines: Vec<(String, u32)>,
        local_x: f32,
        local_y: f32,
        cx: &mut Context<AppState>,
    ) {
        let Some(bar_hwnd) = self.windows.bar_hwnd else {
            return;
        };
        // The pointer may have left the bar during the 300 ms delay without
        // GPUI delivering a hover-exit event; never show in that case.
        if !platform::cursor_in_client(bar_hwnd) {
            self.hide_tooltip(cx);
            return;
        }
        let (width, height) = self
            .windows
            .bar
            .and_then(|handle| {
                handle
                    .update(cx, |_, window, _| {
                        tooltip_size(&lines, window.text_system().as_ref())
                    })
                    .ok()
            })
            .unwrap_or_else(|| fallback_tooltip_size(&lines));
        self.tooltip_visible = true;
        let monitor_generation = self.tooltip_show_generation;
        self.spawn_tooltip_monitor(monitor_generation, cx);
        let placement = platform::place_popup_at_local_point(
            bar_hwnd,
            local_x + 12.0,
            local_y + 16.0,
            width,
            height,
        );
        let (x, y, scale) = placement
            .map(|p| (p.x, p.y, p.scale))
            .unwrap_or((local_x + 12.0, local_y + 16.0, 1.0));
        let topmost = self.config.window.always_on_top;

        if self.windows.tooltip.is_some() && self.tooltip_view.is_some() {
            if let Some(view) = self.tooltip_view.clone() {
                let lines = lines.clone();
                let _ = view.update(cx, |view, cx| view.set_lines(lines, cx));
            }
            if let Some(hwnd) = self.windows.tooltip_hwnd {
                schedule_window_op(cx.foreground_executor(), move || {
                    platform::move_resize_window_logical(hwnd, x, y, width, height, scale);
                    platform::set_topmost(hwnd, topmost);
                    platform::show_window_no_activate(hwnd, true);
                });
            }
            return;
        }

        let bounds = Bounds::new(point(px(x), px(y)), size(px(width), px(height)));
        let state = self.me.upgrade().expect("app state alive");
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| {
            let handle = window.window_handle();
            let hwnd = platform::hwnd_of(window);
            let view = cx.new(|_| TooltipView::new(lines));
            state.update(cx, |s, _| {
                s.windows.tooltip = Some(handle);
                s.windows.tooltip_hwnd = hwnd;
                s.tooltip_view = Some(view.clone());
            });
            if let Some(hwnd) = hwnd {
                schedule_window_op(cx.foreground_executor(), move || {
                    platform::set_topmost(hwnd, topmost);
                });
            }
            view
        })
        .detach_and_log_err(cx);
    }

    pub fn hide_tooltip(&mut self, cx: &mut Context<AppState>) {
        self.tooltip_show_generation = self.tooltip_show_generation.wrapping_add(1);
        self.tooltip_visible = false;
        if let Some(hwnd) = self.windows.tooltip_hwnd {
            schedule_window_op(cx.foreground_executor(), move || {
                platform::show_window_no_activate(hwnd, false);
            });
        }
    }

    /// Hide the tooltip once the pointer leaves the bar's client area. GPUI's
    /// hover callbacks do not always fire when the cursor leaves the window
    /// directly, so the idle sampler checks the real cursor position.
    fn poll_tooltip(&mut self, cx: &mut Context<AppState>) {
        if !self.tooltip_visible {
            return;
        }
        if let Some(bar_hwnd) = self.windows.bar_hwnd {
            if !platform::cursor_in_client(bar_hwnd) {
                self.hide_tooltip(cx);
            }
        }
    }

    /// Dedicated 100 ms cursor watcher for a visible tooltip. The idle sampler
    /// can be parked for up to 10 seconds, so it cannot be relied on for a
    /// prompt close after the pointer leaves the bar.
    fn spawn_tooltip_monitor(&mut self, generation: u64, cx: &mut Context<AppState>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let keep = this
                    .update(cx, |state, cx| {
                        if !state.tooltip_visible || state.tooltip_show_generation != generation
                        {
                            return false;
                        }
                        let Some(bar_hwnd) = state.windows.bar_hwnd else {
                            return false;
                        };
                        if !platform::cursor_in_client(bar_hwnd) {
                            state.hide_tooltip(cx);
                            return false;
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    // -----------------------------------------------------------------
    // Dialog window
    // -----------------------------------------------------------------

    pub fn dialog_visible(&self) -> bool {
        self.exit_dialog_open
            || self.open_conflict.is_some()
            || self.uncertain.is_some()
            || self.message_dialog.is_some()
    }

    pub fn ensure_dialog_window(&mut self, cx: &mut Context<AppState>) {
        if let Some(handle) = self.windows.dialog {
            if handle.update(cx, |_, _, _| ()).is_ok() {
                cx.notify();
                return;
            }
            self.windows.dialog = None;
        }
        if !self.dialog_visible() {
            return;
        }
        let (width, height) = crate::ui::dialog::dialog_size(self);
        let bar_hwnd = self.windows.bar_hwnd;
        let placement = bar_hwnd.and_then(|hwnd| platform::center_popup_on_hwnd_monitor(hwnd, width, height));
        let (x, y) = placement.map(|p| (p.x, p.y)).unwrap_or((320.0, 200.0));
        let bounds = Bounds::new(point(px(x), px(y)), size(px(width), px(height)));
        let state = self.me.upgrade().expect("app state alive");
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            ..Default::default()
        };
        cx.open_window(options, move |window, cx| {
            let handle = window.window_handle();
            state.update(cx, |s, _| s.windows.dialog = Some(handle));
            window.activate_window();
            cx.new(|cx| DialogView::new(state.clone(), window, cx))
        })
        .detach_and_log_err(cx);
    }

    pub fn close_dialog_if_idle(&mut self, cx: &mut Context<AppState>) {
        if self.dialog_visible() {
            return;
        }
        if let Some(handle) = self.windows.dialog.take() {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
    }

    pub fn on_dialog_window_closed(&mut self) {
        self.windows.dialog = None;
        if !self.dialog_visible() {
            self.exit_dialog_open = false;
        }
    }

    // -----------------------------------------------------------------
    // Idle review card
    // -----------------------------------------------------------------

    pub fn show_review_card(&mut self, auto: bool, cx: &mut Context<AppState>) {
        if self.timer.review().is_none() {
            return;
        }
        if let Some(handle) = self.windows.review {
            if handle.update(cx, |_, _, _| ()).is_ok() {
                if !auto {
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                    self.reposition_review(cx);
                }
                return;
            }
            self.windows.review = None;
            self.windows.review_hwnd = None;
        }
        if auto && self.review_auto_shown {
            return;
        }
        let height = self.review_height();
        let bar_hwnd = self.windows.bar_hwnd;
        let placement = bar_hwnd
            .and_then(|hwnd| platform::place_review_card(hwnd, REVIEW_WIDTH, height, 8.0));
        let (x, y) = placement.map(|p| (p.x, p.y)).unwrap_or((120.0, 120.0));
        let bounds = Bounds::new(point(px(x), px(y)), size(px(REVIEW_WIDTH), px(height)));
        let state = self.me.upgrade().expect("app state alive");
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: !auto,
            show: true,
            kind: WindowKind::PopUp,
            is_resizable: false,
            is_minimizable: false,
            is_movable: false,
            ..Default::default()
        };
        let topmost = self.config.window.always_on_top;
        cx.open_window(options, move |window, cx| {
            let handle = window.window_handle();
            let hwnd = platform::hwnd_of(window);
            state.update(cx, |s, _| {
                s.windows.review = Some(handle);
                s.windows.review_hwnd = hwnd;
                s.review_open = true;
                s.review_initial_fg = Some(platform::foreground_window());
            });
            if let Some(hwnd) = hwnd {
                schedule_window_op(cx.foreground_executor(), move || {
                    platform::set_topmost(hwnd, topmost);
                });
            }
            if !auto {
                window.activate_window();
            }
            cx.new(|cx| ReviewView::new(state.clone(), window, cx))
        })
        .detach_and_log_err(cx);
        if auto {
            self.review_auto_shown = true;
        }
        self.review_open = true;
        cx.notify();
    }

    pub fn close_review_card(&mut self, cx: &mut Context<AppState>) {
        self.pending_intent = None;
        self.review_open = false;
        self.review_seen_active = false;
        if let Some(handle) = self.windows.review.take() {
            self.windows.review_hwnd = None;
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
        cx.notify();
    }

    pub fn on_review_window_closed(&mut self) {
        self.windows.review = None;
        self.windows.review_hwnd = None;
        self.review_open = false;
        self.pending_intent = None;
    }

    fn save_review_draft(&self) {
        let Some(info) = self.timer.review() else {
            return;
        };
        let Some(parent) = self.timer.parent().cloned() else {
            return;
        };
        let Some(journal) = &self.journal else {
            return;
        };
        let owner_id = self
            .active_instance()
            .map(|i| i.owner_id.clone())
            .unwrap_or_default();
        let rec = ReviewRecord {
            segment_id: info.segment,
            parent,
            owner_id,
            started_at_ms: self
                .timer
                .active()
                .map(|a| a.started_wall_ms)
                .unwrap_or(info.away_start_ms),
            away_start_ms: info.away_start_ms,
            returned_at_ms: info.returned_at_ms,
            frozen_ms: info.frozen_ms,
            round_prior_ms: info.round_prior_ms,
            reason: info.reason,
            decision: None,
            decision_version: self.review_decision_version,
            fixed_end_ms: None,
            continue_after: false,
            click_ms: None,
            sync_state: crate::storage::journal::ReviewSyncState::Pending,
            sync_error: None,
        };
        let _ = journal
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .save_review_draft(&rec);
        self.persist_snapshot_local();
    }

    fn enter_away(&mut self, away_start_ms: i64, reason: AwayReason, cx: &mut Context<AppState>) {
        if !self.timer.is_running() {
            return;
        }
        let now = platform::now();
        if !self.timer.enter_away(now, away_start_ms, reason) {
            return;
        }
        self.review_auto_shown = false;
        self.review_continue_after = false;
        self.pending_intent = None;
        self.manual_review = false;
        self.save_review_draft();
        cx.notify();
    }

    fn enter_review(&mut self, returned_at_ms: i64, cx: &mut Context<AppState>) {
        if !self.timer.is_away() {
            return;
        }
        if !self.timer.enter_review(returned_at_ms) {
            return;
        }
        self.manual_review = false;
        self.save_review_draft();
        self.show_review_card(true, cx);
        cx.notify();
    }

    /// Confirm a manually verified range after a restart while still Away.
    pub fn confirm_manual_review(&mut self, end_ms: i64, cx: &mut Context<AppState>) {
        if !self.timer.is_away() {
            return;
        }
        self.timer.enter_review(end_ms);
        self.manual_review = false;
        self.save_review_draft();
        self.show_review_card(false, cx);
        cx.notify();
    }

    /// Apply the user's decision. The remote finish is submitted through the
    /// worker with the fixed end time; a continue intent is remembered until
    /// the previous segment settles.
    pub fn resolve_review(&mut self, decision: ReviewDecision, cx: &mut Context<AppState>) {
        let now = platform::now();
        let Some((effect, _total)) = self.timer.resolve_review(decision, now) else {
            return;
        };
        let TimerEffect::FinishSegment {
            segment_id,
            parent,
            started_at_ms,
            ended_at_ms,
            elapsed_ms,
        } = effect
        else {
            return;
        };
        let title = segment_title(&parent.title, started_at_ms, Some(ended_at_ms), elapsed_ms);
        let continue_after = self.review_continue_after
            || matches!(self.pending_intent, Some(PendingIntent::Play));
        let click_ms = now.wall_ms;
        let decision_version = self.review_decision_version.saturating_add(1);
        self.persist_snapshot_local();
        if let Some(worker) = &self.worker {
            worker.send(WorkerCommand::SettleReview {
                segment_id,
                decision,
                decision_version,
                ended_at_ms,
                elapsed_ms,
                title,
                snapshot: self.timer.snapshot(),
                continue_after,
                click_ms: Some(click_ms),
            });
        }
        self.review_decision_version = decision_version;
        if continue_after {
            self.pending_continue = Some(click_ms);
        }
        match self.pending_intent.take() {
            Some(PendingIntent::Stop) => {
                self.timer.reset_to_idle();
                self.persist_snapshot_local();
            }
            Some(PendingIntent::SwitchTask(task_id)) => {
                self.apply_select_task_id(task_id, cx);
            }
            _ => {}
        }
        self.close_review_card(cx);
        cx.notify();
    }

    pub fn on_review_settled(
        &mut self,
        segment_id: Uuid,
        ok: bool,
        duplicate: bool,
        error: Option<String>,
        cx: &mut Context<AppState>,
    ) {
        if ok {
            if let Some(journal) = &self.journal {
                let _ = journal
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .mark_review_done(segment_id);
            }
            if duplicate {
                self.pending_continue = None;
                self.continue_prompt_pending = false;
            } else if self.continue_prompt_pending {
                // The previous write failed at decision time; the intent is
                // preserved but the waiting time must not be back-filled.
                self.continue_prompt_pending = false;
                self.pending_continue = None;
                self.notice = Some("上一段已写入 Vikunja，请手动继续计时。".into());
            } else if let Some(click_ms) = self.pending_continue.take() {
                if self.timer.is_paused() {
                    let now = platform::now();
                    if let Some(effect) = self.timer.continue_round_at(click_ms, now) {
                        self.dispatch_step(
                            Step {
                                effects: vec![effect],
                                ..Default::default()
                            },
                            cx,
                        );
                    }
                }
            }
        } else {
            let message = error.unwrap_or_else(|| "未知错误".to_string());
            if self.pending_continue.take().is_some() {
                self.continue_prompt_pending = true;
            }
            self.notice = Some(format!(
                "上段写入失败：{message}。继续意图已保留，恢复后请手动继续计时。"
            ));
            if let Some(journal) = &self.journal {
                let _ = journal
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .mark_review_pending_error(segment_id, message);
            }
        }
        cx.notify();
    }

    pub fn on_review_conflict(&mut self, message: String, cx: &mut Context<AppState>) {
        self.show_message(
            "远端记录已被修改",
            format!("{message}\n\n请先在 Vikunja 中检查该子任务，然后重新处理这段时间。"),
            "知道了",
            MessageAction::Close,
            cx,
        );
        cx.notify();
    }

    /// Sample idle input. Only a running timer can enter Away; a still-Away
    /// interval returns on the first observed new input. Input while locked is
    /// ignored, and an automatic wake is never treated as a return.
    fn sample_idle(&mut self, cx: &mut Context<AppState>) {
        if self.session_locked {
            return;
        }
        if self.timer.is_running() {
            if !self.config.idle.enabled {
                return;
            }
            let sample = sample_idle();
            self.idle_sample = Some(sample);
            let Some(_idle_ms) = sample.idle_ms else {
                return;
            };
            let Some(last_input) = sample.last_input_ms() else {
                return;
            };
            let Some(segment_start) = self.timer.active().map(|a| a.started_wall_ms) else {
                return;
            };
            let now = platform::now();
            let threshold = self.config.idle.threshold_ms();
            if is_idle(now, last_input, segment_start, threshold) {
                let away_start = idle_origin_ms(last_input, segment_start);
                self.enter_away(away_start, AwayReason::Idle, cx);
            }
        } else if self.timer.is_away() {
            let sample = sample_idle();
            self.idle_sample = Some(sample);
            let Some(_idle_ms) = sample.idle_ms else {
                return;
            };
            let Some(last_input) = sample.last_input_ms() else {
                return;
            };
            let Some(info) = self.timer.review() else {
                return;
            };
            if last_input > info.away_start_ms {
                self.enter_review(last_input, cx);
            }
        }
    }

    fn on_session_event(&mut self, event: SessionEvent, cx: &mut Context<AppState>) {
        let now = platform::now();
        match event {
            SessionEvent::Lock => {
                self.session_locked = true;
                if self.config.idle.pause_on_lock && self.timer.is_running() {
                    self.enter_away(now.wall_ms, AwayReason::Locked, cx);
                } else if self.timer.is_away() && self.timer.merge_away_start(now.wall_ms) {
                    self.save_review_draft();
                }
            }
            SessionEvent::Unlock => {
                self.session_locked = false;
                if self.timer.is_away() && !self.session_suspended {
                    self.enter_review(now.wall_ms, cx);
                }
            }
            SessionEvent::Suspend => {
                self.session_suspended = true;
                if self.config.idle.pause_on_sleep && self.timer.is_running() {
                    self.enter_away(now.wall_ms, AwayReason::Suspended, cx);
                } else if self.timer.is_away() && self.timer.merge_away_start(now.wall_ms) {
                    self.save_review_draft();
                }
            }
            SessionEvent::ResumeAutomatic => {
                self.session_suspended = false;
                // Automatic wake does not mean the person returned; wait for
                // unlock or new input.
            }
            SessionEvent::Logoff => {
                self.persist_snapshot_local();
                self.quit_now(cx);
            }
        }
        cx.notify();
    }

    /// Close the review card when the foreground window moves away from it.
    /// The initial foreground window is remembered so an auto-shown card does
    /// not close immediately; the first foreground change afterwards collapses
    /// it.
    fn poll_review_foreground(&mut self, cx: &mut Context<AppState>) {
        if !self.review_open {
            return;
        }
        let fg = platform::foreground_window();
        if fg == self.windows.review_hwnd {
            self.review_seen_active = true;
            return;
        }
        if self.review_seen_active || self.review_initial_fg.is_some_and(|initial| initial != fg)
        {
            self.close_review_card(cx);
        }
    }

    // -----------------------------------------------------------------
    // Catalog refresh helpers
    // -----------------------------------------------------------------

    pub fn set_picker_query(&mut self, query: String, cx: &mut Context<AppState>) {
        if self.picker_open {
            let _ = query;
            cx.notify();
        }
    }
}

// ===========================================================================
// Timer actions, worker events, conflicts, exit flow and settings persistence
// ===========================================================================

use crate::api::client::ApiError;
use crate::storage::journal::{FinishState, StepState};

fn parse_end_time_checked(input: &str, now_ms: i64, start_ms: i64) -> Result<i64, String> {
    let end = parse_local_end_time(input, now_ms)
        .ok_or_else(|| "结束时间格式应为 HH:MM（今天）或 YYYY-MM-DD HH:MM。".to_string())?;
    if end < start_ms {
        return Err("结束时间不能早于开始时间。".into());
    }
    if end > now_ms + 60_000 {
        return Err("结束时间不能晚于当前时间。".into());
    }
    Ok(end)
}

impl AppState {
    fn current_task_ref(&self, id: i64) -> Option<TaskRef> {
        self.catalog
            .task_ref_by_id(id)
            .or_else(|| self.timer.parent().filter(|p| p.id == id).cloned())
    }

    fn update_selection_config(&mut self, id: i64) {
        let Some(inst_id) = self.active_instance_id.clone() else {
            return;
        };
        self.config.record_recent(&inst_id, id, 8);
        if let Some(inst) = self.config.instances.get_mut(&inst_id) {
            inst.last_selected = Some(id);
        }
        self.save_config_quietly();
    }

    fn sync_block_reason(&self) -> Option<String> {
        if matches!(self.sync.state, SyncState::Pending | SyncState::Conflict) || self.sync.uncertain > 0 {
            return Some(
                self.sync
                    .message
                    .clone()
                    .unwrap_or_else(|| "上一段工时尚未同步完成。".into()),
            );
        }
        if let Some(j) = &self.journal {
            let has_unsettled = j
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .has_unsettled()
                .unwrap_or(false);
            if has_unsettled && self.sync.state != SyncState::Sending {
                return Some(
                    self.sync
                        .message
                        .clone()
                        .unwrap_or_else(|| "上一段工时尚未结算完成。".into()),
                );
            }
        }
        None
    }

    pub fn play(&mut self, cx: &mut Context<AppState>) {
        if !self.configured {
            self.open_settings(cx);
            return;
        }
        if self.timer.is_away_or_review() {
            self.pending_intent = Some(PendingIntent::Play);
            self.show_review_card(false, cx);
            return;
        }
        if self.timer.is_running() {
            return;
        }
        if let Some(reason) = self.sync_block_reason() {
            if let Some(worker) = &self.worker {
                worker.send(WorkerCommand::Retry);
            }
            self.show_message(
                "上一段尚未结算完成",
                format!(
                    "{reason}\n\n未完成旧段结算前不会开始新的计时段。请联网后重试同步。"
                ),
                "重试同步",
                MessageAction::RetrySync,
                cx,
            );
            return;
        }
        let selected = self.timer.selected_id();
        let task = selected.and_then(|id| self.current_task_ref(id));
        let now = platform::now();
        let step = self.timer.handle(Action::Play, now, task);
        if step.open_picker {
            self.open_picker(cx);
            return;
        }
        self.dispatch_step(step, cx);
    }

    pub fn pause(&mut self, cx: &mut Context<AppState>) {
        if !self.timer.is_running() {
            return;
        }
        // Sample once before pausing so an unnoticed absence is not lost.
        self.sample_idle(cx);
        if !self.timer.is_running() {
            return;
        }
        let step = self.timer.handle(Action::Pause, platform::now(), None);
        self.dispatch_step(step, cx);
    }

    pub fn stop(&mut self, cx: &mut Context<AppState>) {
        if self.timer.is_idle() {
            return;
        }
        if self.timer.is_away_or_review() {
            self.pending_intent = Some(PendingIntent::Stop);
            self.show_review_card(false, cx);
            return;
        }
        self.sample_idle(cx);
        if self.timer.is_away_or_review() {
            self.pending_intent = Some(PendingIntent::Stop);
            self.show_review_card(false, cx);
            return;
        }
        let step = self.timer.handle(Action::Stop, platform::now(), None);
        self.dispatch_step(step, cx);
    }

    pub fn toggle_play(&mut self, cx: &mut Context<AppState>) {
        if self.picker_open {
            self.close_picker(cx);
        }
        if self.timer.is_away_or_review() {
            self.pending_intent = Some(PendingIntent::Play);
            self.show_review_card(false, cx);
            return;
        }
        if self.timer.is_running() {
            self.pause(cx);
        } else {
            self.play(cx);
        }
    }

    pub fn retry_sync(&mut self, cx: &mut Context<AppState>) {
        if let Some(u) = self.parked_uncertain.take() {
            self.uncertain = Some(u);
            self.ensure_dialog_window(cx);
        }
        if let Some(worker) = &self.worker {
            worker.send(WorkerCommand::Retry);
        }
        self.notice = None;
        cx.notify();
    }

    pub fn tick(&mut self, cx: &mut Context<AppState>) {
        if !self.timer.is_running() {
            return;
        }
        let now = platform::now();
        match self.timer.tick(now) {
            Some(ClockNotice::ClockAdjusted { added_ms }) => {
                self.notice = Some(format!(
                    "检测到系统休眠/挂起，已补算 {} 分钟。",
                    (added_ms / 60_000).max(1)
                ));
                self.persist_snapshot_local();
            }
            Some(ClockNotice::ClockRollback { skew_ms }) => {
                let secs = (skew_ms / 1000).max(1);
                self.notice = Some(format!("检测到系统时钟回退约 {secs} 秒，请修正系统时间。"));
                self.show_message(
                    "系统时间回退",
                    format!(
                        "检测到 Windows 系统时钟回退约 {secs} 秒。\n\n请修正系统时间。本轮计时将按单调时钟继续，结束时间不会早于开始时间。"
                    ),
                    "知道了",
                    MessageAction::Close,
                    cx,
                );
            }
            None => {}
        }
    }

    fn persist_snapshot_local(&self) {
        if let Some(j) = &self.journal {
            let _ = j
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .save_timer_snapshot(&self.timer.snapshot());
        }
    }

    fn dispatch_step(&mut self, step: Step, cx: &mut Context<AppState>) {
        let owner_id = self
            .active_instance()
            .map(|i| i.owner_id.clone())
            .unwrap_or_default();
        let mut commands: Vec<WorkerCommand> = Vec::new();
        for effect in step.effects {
            match effect {
                TimerEffect::StartSegment {
                    segment_id,
                    parent,
                    started_at_ms,
                    round_prior_ms,
                } => {
                    let record = SegmentRecord::new_running(
                        segment_id,
                        parent,
                        owner_id.clone(),
                        started_at_ms,
                        round_prior_ms,
                    );
                    let parent_id = record.parent.id;
                    commands.push(WorkerCommand::StartSegment {
                        record,
                        snapshot: self.timer.snapshot(),
                    });
                    self.update_selection_config(parent_id);
                }
                TimerEffect::FinishSegment {
                    segment_id,
                    parent,
                    started_at_ms,
                    ended_at_ms,
                    elapsed_ms,
                } => {
                    let title = segment_title(
                        &parent.title,
                        started_at_ms,
                        Some(ended_at_ms),
                        elapsed_ms,
                    );
                    commands.push(WorkerCommand::FinishSegment {
                        segment_id,
                        ended_at_ms,
                        elapsed_ms,
                        title,
                        snapshot: self.timer.snapshot(),
                    });
                }
            }
        }
        if let Some(sel) = self.timer.selected_id() {
            if let Some(inst_id) = self.active_instance_id.clone() {
                let mut changed = false;
                if let Some(inst) = self.config.instances.get_mut(&inst_id) {
                    if inst.last_selected != Some(sel) {
                        inst.last_selected = Some(sel);
                        changed = true;
                    }
                }
                if changed {
                    self.save_config_quietly();
                }
            }
        }
        self.persist_snapshot_local();
        for cmd in commands {
            if let Some(worker) = &self.worker {
                worker.send(cmd);
            }
        }
        if let Some(worker) = &self.worker {
            if !matches!(self.sync.state, SyncState::Sending) {
                // Optimistic hint; the worker confirms the real state.
                worker.send(WorkerCommand::Retry);
            }
        }
        if step
            .notices
            .iter()
            .any(|n| matches!(n, ClockNotice::ClockRollback { .. }))
        {
            let secs = step
                .notices
                .iter()
                .find_map(|n| match n {
                    ClockNotice::ClockRollback { skew_ms } => Some((skew_ms / 1000).max(1)),
                    _ => None,
                })
                .unwrap_or(1);
            self.notice = Some(format!(
                "检测到系统时钟回退约 {secs} 秒，已按单调时钟修正结束时间，请检查系统时间。"
            ));
        }
        cx.notify();
    }

    /// Called by the picker when the user confirms a task (Enter or click).
    pub fn select_task(&mut self, task_id: i64, cx: &mut Context<AppState>) {
        if self.timer.is_away_or_review() {
            self.pending_intent = Some(PendingIntent::SwitchTask(task_id));
            self.close_picker(cx);
            self.show_review_card(false, cx);
            return;
        }
        if self.timer.parent().map(|p| p.id) == Some(task_id) {
            // Selecting the current task only closes the picker.
            self.close_picker(cx);
            return;
        }
        if !self.configured {
            self.apply_select_task_id(task_id, cx);
            self.close_picker(cx);
            return;
        }
        if self.timer.is_running() && self.timer.selected_id() != Some(task_id) {
            // Check active remote segments before switching.
            if self.pending_switch.is_some() {
                return;
            }
            self.pending_switch = Some(task_id);
            self.send_check_active(CheckPurpose::SwitchTask(task_id), cx);
            self.close_picker(cx);
        } else {
            self.apply_select_task_id(task_id, cx);
            self.close_picker(cx);
        }
    }

    fn apply_select_task_id(&mut self, task_id: i64, cx: &mut Context<AppState>) {
        self.pending_switch = None;
        let Some(task_ref) = self.catalog.task_ref_by_id(task_id) else {
            self.show_message(
                "无法选择任务",
                format!("本地缓存中找不到任务 #{task_id}，请刷新候选列表后重试。"),
                "知道了",
                MessageAction::Close,
                cx,
            );
            return;
        };
        let now = platform::now();
        let step = self.timer.handle(Action::Select(task_id), now, Some(task_ref));
        self.dispatch_step(step, cx);
    }

    // -----------------------------------------------------------------
    // Worker events
    // -----------------------------------------------------------------

    pub fn on_worker_event(&mut self, event: WorkerEvent, cx: &mut Context<AppState>) {
        match event {
            WorkerEvent::SyncStatus {
                state,
                pending,
                uncertain,
                message,
            } => {
                self.sync = SyncInfo {
                    state,
                    pending,
                    uncertain,
                    message,
                };
                if uncertain == 0 {
                    self.uncertain = None;
                    self.parked_uncertain = None;
                }
                if state == SyncState::Clean
                    && self.continue_prompt_pending
                    && !self.timer.is_running()
                {
                    self.continue_prompt_pending = false;
                    self.notice = Some("上一段已写入 Vikunja，请手动继续计时。".into());
                }
                self.close_dialog_if_idle(cx);
                cx.notify();
            }
            WorkerEvent::CatalogProjects {
                request_id,
                projects,
            } => {
                if self.catalog.request_id == Some(request_id) {
                    self.catalog.projects = projects;
                    self.catalog.loaded = true;
                    cx.notify();
                }
            }
            WorkerEvent::CatalogTasksPage {
                request_id,
                page,
                total_pages,
                tasks,
                done,
            } => {
                if self.catalog.request_id == Some(request_id) {
                    self.catalog.merge_tasks_page(page, tasks);
                    self.catalog.pages_loaded = page;
                    self.catalog.total_pages = total_pages;
                    self.catalog.loading = !done;
                    cx.notify();
                }
            }
            WorkerEvent::CatalogDone { request_id } => {
                if self.catalog.request_id == Some(request_id) {
                    self.catalog.loading = false;
                    cx.notify();
                }
            }
            WorkerEvent::CatalogError {
                request_id,
                message,
            } => {
                if self.catalog.request_id == Some(request_id) {
                    self.catalog.loading = false;
                    self.catalog.last_error = Some(message);
                    cx.notify();
                }
            }
            WorkerEvent::ConnectionResult {
                request_id,
                report,
            } => {
                self.connection_results.insert(request_id, report);
                if self.connection_results.len() > 32 {
                    let mut keys: Vec<u64> = self.connection_results.keys().copied().collect();
                    keys.sort_unstable();
                    for key in keys.iter().take(keys.len() - 16) {
                        self.connection_results.remove(key);
                    }
                }
                cx.notify();
            }
            WorkerEvent::ActiveCheckResult {
                request_id,
                purpose,
                local_active_session,
                open_records,
                error,
            } => {
                self.on_active_check_result(
                    request_id,
                    purpose,
                    local_active_session,
                    open_records,
                    error,
                    cx,
                );
            }
            WorkerEvent::ResolveResult {
                request_id,
                failed,
            } => {
                self.on_resolve_result(request_id, failed, cx);
            }
            WorkerEvent::CreateUncertain {
                segment_id,
                checked_not_found,
                error,
            } => {
                self.uncertain = Some(UncertainConflict {
                    kind: UncertainKind::Create(segment_id),
                    checked_not_found,
                    error,
                    busy: false,
                });
                self.ensure_dialog_window(cx);
                cx.notify();
            }
            WorkerEvent::RelationUncertain { segment_id, error } => {
                self.uncertain = Some(UncertainConflict {
                    kind: UncertainKind::Relation(segment_id),
                    checked_not_found: false,
                    error,
                    busy: false,
                });
                self.ensure_dialog_window(cx);
                cx.notify();
            }
            WorkerEvent::ReviewSettled {
                segment_id,
                ok,
                duplicate,
                error,
            } => {
                self.on_review_settled(segment_id, ok, duplicate, error, cx);
            }
            WorkerEvent::ReviewConflict { message } => {
                self.on_review_conflict(message, cx);
            }
        }
    }

    fn on_active_check_result(
        &mut self,
        request_id: u64,
        purpose: CheckPurpose,
        local_active_session: Option<Uuid>,
        open_records: Vec<OpenRecord>,
        error: Option<ApiError>,
        cx: &mut Context<AppState>,
    ) {
        if self.latest_active_check != Some(request_id) {
            return;
        }
        self.latest_active_check = None;
        match purpose {
            CheckPurpose::Startup => {
                if !open_records.is_empty() {
                    self.pending_switch = None;
                    self.show_open_conflict(open_records, None, local_active_session, cx);
                }
            }
            CheckPurpose::FocusGained => {
                if !open_records.is_empty() && self.open_conflict.is_none() {
                    self.show_open_conflict(open_records, None, local_active_session, cx);
                }
            }
            CheckPurpose::SwitchTask(task_id) => {
                if open_records.is_empty() {
                    self.pending_switch = None;
                    let _ = error;
                    self.apply_select_task_id(task_id, cx);
                } else {
                    self.pending_switch = None;
                    self.show_open_conflict(open_records, Some(task_id), local_active_session, cx);
                }
            }
        }
    }

    fn show_open_conflict(
        &mut self,
        records: Vec<OpenRecord>,
        pending_switch: Option<i64>,
        _local_active_session: Option<Uuid>,
        cx: &mut Context<AppState>,
    ) {
        let local_active = if self.timer.is_running() || self.timer.is_away_or_review() {
            let parent_title = self
                .timer
                .parent()
                .map(|p| p.title.clone())
                .unwrap_or_else(|| {
                    self.timer
                        .active()
                        .map(|a| format!("任务 #{}", a.parent_id))
                        .unwrap_or_default()
                });
            let journal_child = self.timer.active_segment_id().and_then(|sid| {
                self.journal.as_ref().and_then(|j| {
                    j.lock()
                        .ok()
                        .and_then(|g| g.get_segment(sid).ok().flatten())
                        .and_then(|s| s.child_task_id)
                })
            });
            self.timer.active().map(|a| LocalActiveInfo {
                session_id: a.segment_id,
                parent_title,
                started_at_ms: a.started_wall_ms,
                child_task_id: journal_child.or(a.child_task_id),
            })
        } else {
            None
        };
        self.open_conflict = Some(OpenConflict {
            local_active,
            records,
            pending_switch,
            close_request_id: None,
            error: None,
        });
        self.pending_keep = None;
        self.ensure_dialog_window(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------
    // Conflict resolution (multiple open records)
    // -----------------------------------------------------------------

    pub fn resolve_open_conflict(
        &mut self,
        keep: KeepChoice,
        end_inputs: &HashMap<String, String>,
        cx: &mut Context<AppState>,
    ) {
        let Some(conflict) = self.open_conflict.clone() else {
            return;
        };
        if conflict.close_request_id.is_some() {
            return;
        }
        let now = platform::now();
        let mut close: Vec<CloseDecision> = Vec::new();
        let mut pending_keep: Option<KeepTarget> = None;
        let local_key = "local".to_string();
        if let Some(local) = &conflict.local_active {
            if matches!(keep, KeepChoice::Local) {
                pending_keep = Some(KeepTarget::Local);
            } else {
                let Some(child_id) = local.child_task_id else {
                    let mut c = conflict.clone();
                    c.error = Some(
                        "本机当前记录尚未在 Vikunja 中建立子任务，无法结束它；请选择保留本机记录。"
                            .into(),
                    );
                    self.open_conflict = Some(c);
                    cx.notify();
                    return;
                };
                let input = end_inputs.get(&local_key).cloned().unwrap_or_default();
                match parse_end_time_checked(&input, now.wall_ms, local.started_at_ms) {
                    Ok(end_ms) => close.push(CloseDecision {
                        session_id: Some(local.session_id),
                        child_task_id: child_id,
                        parent_id: None,
                        parent_title: Some(local.parent_title.clone()),
                        started_at_ms: local.started_at_ms,
                        ended_at_ms: end_ms,
                    }),
                    Err(msg) => {
                        let mut c = conflict.clone();
                        c.error = Some(format!("本机当前记录：{msg}"));
                        self.open_conflict = Some(c);
                        cx.notify();
                        return;
                    }
                }
            }
        }
        for rec in &conflict.records {
            let key = format!("remote:{}", rec.session_id);
            if matches!(&keep, KeepChoice::Remote(id) if *id == rec.session_id) {
                pending_keep = Some(KeepTarget::Remote(rec.clone()));
                continue;
            }
            let input = end_inputs.get(&key).cloned().unwrap_or_default();
            match parse_end_time_checked(&input, now.wall_ms, rec.started_at_ms) {
                Ok(end_ms) => close.push(CloseDecision {
                    session_id: Some(rec.session_id),
                    child_task_id: rec.child_task_id,
                    parent_id: Some(rec.parent_id),
                    parent_title: None,
                    started_at_ms: rec.started_at_ms,
                    ended_at_ms: end_ms,
                }),
                Err(msg) => {
                    let mut c = conflict.clone();
                    c.error = Some(format!("记录 #{}：{msg}", rec.child_task_id));
                    self.open_conflict = Some(c);
                    cx.notify();
                    return;
                }
            }
        }
        let request_id = self.next_id();
        self.pending_keep = pending_keep;
        let mut c = conflict;
        c.error = None;
        c.close_request_id = Some(request_id);
        self.open_conflict = Some(c);
        if let Some(worker) = &self.worker {
            worker.send(WorkerCommand::ResolveActive { request_id, close });
        }
        cx.notify();
    }

    fn on_resolve_result(&mut self, request_id: u64, failed: Vec<String>, cx: &mut Context<AppState>) {
        let Some(conflict) = self.open_conflict.as_mut() else {
            return;
        };
        if conflict.close_request_id != Some(request_id) {
            return;
        }
        conflict.close_request_id = None;
        if !failed.is_empty() {
            conflict.error = Some(format!(
                "部分记录未能结束：{}。请检查网络连接后重试。",
                failed.join("；")
            ));
            cx.notify();
            return;
        }
        let conflict = self.open_conflict.take().expect("conflict exists");
        let keep = self.pending_keep.take();
        if let Some(KeepTarget::Remote(rec)) = keep {
            self.adopt_remote_record(rec, cx);
        }
        self.persist_snapshot_local();
        self.close_dialog_if_idle(cx);
        if let Some(task_id) = conflict.pending_switch {
            self.apply_select_task_id(task_id, cx);
        } else {
            cx.notify();
        }
    }

    fn adopt_remote_record(&mut self, rec: OpenRecord, cx: &mut Context<AppState>) {
        let now = platform::now();
        let (leaf, path) = self.catalog.project_path(rec.project_id);
        let task_ref = self.catalog.task_ref_by_id(rec.parent_id).unwrap_or_else(|| TaskRef {
            id: rec.parent_id,
            project_id: rec.project_id,
            title: format!("任务 #{}", rec.parent_id),
            project_title: leaf,
            project_path: path,
            identifier: None,
            project_color: self.catalog.project_color(rec.project_id),
        });
        let owner_id = self
            .active_instance()
            .map(|i| i.owner_id.clone())
            .unwrap_or_default();
        self.timer.adopt_running(
            task_ref.clone(),
            rec.session_id,
            rec.started_at_ms,
            Some(rec.child_task_id),
            now,
        );
        if let Some(j) = &self.journal {
            let record = SegmentRecord {
                segment_id: rec.session_id,
                parent: task_ref,
                owner_id,
                started_at_ms: rec.started_at_ms,
                ended_at_ms: None,
                elapsed_ms: None,
                round_prior_ms: 0,
                child_task_id: Some(rec.child_task_id),
                create_state: StepState::Done,
                relation_state: StepState::Done,
                finish_state: FinishState::None,
                finish_title: None,
                create_error: None,
                relation_error: None,
                finish_error: None,
                attempts: 0,
            };
            let guard = j.lock().unwrap_or_else(|p| p.into_inner());
            let _ = guard.upsert_adopted_segment(&record);
            let _ = guard.save_timer_snapshot(&self.timer.snapshot());
        }
        if let Some(worker) = &self.worker {
            worker.send(WorkerCommand::PersistSnapshot {
                snapshot: self.timer.snapshot(),
            });
        }
        if let Some(inst_id) = self.active_instance_id.clone() {
            self.config.record_recent(&inst_id, rec.parent_id, 8);
            if let Some(inst) = self.config.instances.get_mut(&inst_id) {
                inst.last_selected = Some(rec.parent_id);
            }
            self.save_config_quietly();
        }
        cx.notify();
    }

    pub fn cancel_open_conflict(&mut self, cx: &mut Context<AppState>) {
        if let Some(conflict) = self.open_conflict.as_ref() {
            if conflict.close_request_id.is_some() {
                return;
            }
        }
        self.open_conflict = None;
        self.pending_keep = None;
        self.pending_switch = None;
        self.close_dialog_if_idle(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------
    // Uncertain create/relation conflicts
    // -----------------------------------------------------------------

    pub fn recheck_create(&mut self, cx: &mut Context<AppState>) {
        let Some(u) = self.uncertain.as_mut() else { return };
        if let UncertainKind::Create(segment_id) = u.kind {
            if u.busy {
                return;
            }
            u.busy = true;
            u.error = None;
            if let Some(worker) = &self.worker {
                worker.send(WorkerCommand::RecheckCreate { segment_id });
            }
            cx.notify();
        }
    }

    pub fn confirm_resend_create(&mut self, cx: &mut Context<AppState>) {
        let Some(u) = &self.uncertain else { return };
        if let UncertainKind::Create(segment_id) = u.kind {
            if !u.checked_not_found || u.busy {
                return;
            }
            if let Some(worker) = &self.worker {
                worker.send(WorkerCommand::ConfirmResendCreate { segment_id });
            }
            self.uncertain = None;
            self.close_dialog_if_idle(cx);
            cx.notify();
        }
    }

    pub fn confirm_retry_relation(&mut self, cx: &mut Context<AppState>) {
        let Some(u) = &self.uncertain else { return };
        if let UncertainKind::Relation(segment_id) = u.kind {
            if u.busy {
                return;
            }
            if let Some(worker) = &self.worker {
                worker.send(WorkerCommand::ConfirmRetryRelation { segment_id });
            }
            self.uncertain = None;
            self.close_dialog_if_idle(cx);
            cx.notify();
        }
    }

    pub fn dismiss_uncertain(&mut self, cx: &mut Context<AppState>) {
        if let Some(u) = self.uncertain.take() {
            self.parked_uncertain = Some(u);
        }
        self.close_dialog_if_idle(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------
    // Message dialog
    // -----------------------------------------------------------------

    pub fn show_message(
        &mut self,
        title: impl Into<String>,
        body: impl Into<String>,
        primary_label: impl Into<String>,
        action: MessageAction,
        cx: &mut Context<AppState>,
    ) {
        self.message_dialog = Some(MessageDialog {
            title: title.into(),
            body: body.into(),
            primary_label: primary_label.into(),
            action,
        });
        self.ensure_dialog_window(cx);
        cx.notify();
    }

    pub fn dismiss_message_dialog(&mut self, cx: &mut Context<AppState>) {
        self.message_dialog = None;
        self.close_dialog_if_idle(cx);
        cx.notify();
    }

    pub fn handle_message_action(&mut self, cx: &mut Context<AppState>) {
        let Some(dialog) = self.message_dialog.take() else {
            return;
        };
        match dialog.action {
            MessageAction::RetrySync => {
                self.close_dialog_if_idle(cx);
                self.retry_sync(cx);
            }
            MessageAction::OpenSettings => {
                self.close_dialog_if_idle(cx);
                self.open_settings(cx);
            }
            MessageAction::Close => {
                self.close_dialog_if_idle(cx);
                cx.notify();
            }
        }
    }

    // -----------------------------------------------------------------
    // Exit flow
    // -----------------------------------------------------------------

    pub fn request_exit(&mut self, cx: &mut Context<AppState>) {
        if self.timer.is_away_or_review() {
            self.exit_hold_enabled = false;
            self.exit_dialog_open = true;
            self.ensure_dialog_window(cx);
            cx.notify();
            return;
        }
        if self.timer.is_running() {
            let established = self
                .timer
                .active_segment_id()
                .and_then(|sid| {
                    self.journal.as_ref().and_then(|j| {
                        j.lock()
                            .ok()
                            .and_then(|g| g.get_segment(sid).ok().flatten())
                    })
                })
                .map(|s| s.create_state == StepState::Done && s.relation_state == StepState::Done)
                .unwrap_or(false);
            self.exit_hold_enabled = established;
            self.exit_dialog_open = true;
            self.ensure_dialog_window(cx);
            cx.notify();
        } else {
            self.quit_now(cx);
        }
    }

    pub fn cancel_exit_dialog(&mut self, cx: &mut Context<AppState>) {
        if self.exit_dialog_open {
            self.exit_dialog_open = false;
            self.close_dialog_if_idle(cx);
            cx.notify();
        }
    }

    pub fn exit_stop_and_quit(&mut self, cx: &mut Context<AppState>) {
        self.exit_dialog_open = false;
        if self.timer.is_running() {
            let step = self.timer.handle(Action::Stop, platform::now(), None);
            self.dispatch_step(step, cx);
        }
        self.persist_snapshot_local();
        self.quit_now(cx);
    }

    /// Save the pending review draft and quit. The review is restored on the
    /// next start and can then be resolved.
    pub fn exit_save_pending_and_quit(&mut self, cx: &mut Context<AppState>) {
        if !self.timer.is_away_or_review() {
            return;
        }
        self.exit_dialog_open = false;
        self.save_review_draft();
        self.persist_snapshot_local();
        self.quit_now(cx);
    }

    pub fn exit_keep_timing_and_quit(&mut self, cx: &mut Context<AppState>) {
        if !self.exit_hold_enabled {
            return;
        }
        self.exit_dialog_open = false;
        self.persist_snapshot_local();
        self.quit_now(cx);
    }

    fn quit_now(&mut self, cx: &mut Context<AppState>) {
        self.save_config_quietly();
        cx.quit();
    }

    // -----------------------------------------------------------------
    // Settings: connection test and save
    // -----------------------------------------------------------------

    pub fn request_test_connection(
        &mut self,
        url: String,
        token: SecretString,
        allow_loopback_http: bool,
    ) -> u64 {
        let request_id = self.next_id();
        if let Some(worker) = &self.worker {
            worker.send(WorkerCommand::TestConnection {
                request_id,
                url,
                token,
                allow_loopback_http,
            });
        }
        request_id
    }

    /// True when the draft changes only local preferences (appearance, idle
    /// detection, window behavior) and leaves the connection untouched. Such
    /// changes must save without requiring a fresh connection test.
    pub fn can_save_local_preferences(&self, draft: &SettingsDraft) -> bool {
        let Some(inst) = self.active_instance() else {
            return false;
        };
        if !self.configured
            || draft.clear_saved_token
            || !draft.token.trim().is_empty()
            || draft.allow_loopback_http != inst.allow_loopback_http
            || draft.scope != inst.scope
        {
            return false;
        }
        normalize_api_url(&draft.url, draft.allow_loopback_http)
            .map(|url| url.as_str() == inst.api_url)
            .unwrap_or(false)
    }

    pub fn save_local_preferences(
        &mut self,
        draft: &SettingsDraft,
        cx: &mut Context<AppState>,
    ) -> Result<(), String> {
        if !self.can_save_local_preferences(draft) {
            return Err("连接配置已变更，请先重新测试连接。".into());
        }
        let mut new_config = self.config.clone();
        new_config.window.always_on_top = draft.always_on_top;
        new_config.window.remember_position = draft.remember_position;
        new_config.idle = IdlePrefs {
            enabled: draft.idle_enabled,
            threshold_minutes: draft.idle_threshold_minutes,
            pause_on_lock: draft.pause_on_lock,
            pause_on_sleep: draft.pause_on_sleep,
        };
        new_config.appearance.theme = draft.theme;
        new_config
            .save_atomic(&self.config_path)
            .map_err(|err| format!("保存配置失败，旧配置保持不变：{err}"))?;
        self.config = new_config;
        self.apply_topmost(cx);
        let old_light = theme::is_light();
        let new_light = theme::apply_mode(self.config.appearance.theme);
        if old_light != new_light {
            cx.refresh_windows();
        }
        self.notice = None;
        cx.notify();
        Ok(())
    }

    pub fn save_settings(
        &mut self,
        draft: &SettingsDraft,
        report: &ConnectionReport,
        cx: &mut Context<AppState>,
    ) -> Result<(), String> {
        let base_url = normalize_api_url(&draft.url, draft.allow_loopback_http)
            .map_err(|e| e.to_string())?;
        let api_url = base_url.as_str().to_string();
        if !report.is_success() {
            return Err("连接校验尚未通过，无法保存。请先点击“测试连接”。".into());
        }
        let existing = self.config.find_instance_by_url(&api_url).cloned();
        let same_active = existing
            .as_ref()
            .map(|i| self.active_instance_id.as_deref() == Some(i.instance_id.as_str()))
            .unwrap_or(false);
        let token_input = draft.token.trim().to_string();
        let token: SecretString = if !token_input.is_empty() {
            SecretString::new(token_input.clone())
        } else if let Some(inst) = &existing {
            let saved = self
                .credentials
                .read(&inst.credential_ref)
                .map_err(|e| format!("读取已保存的令牌失败：{e}"))?;
            match saved {
                Some(secret) if !secret.trim().is_empty() => SecretString::new(secret),
                _ => return Err("该实例尚未保存令牌，请输入 API Token。".into()),
            }
        } else {
            return Err("请输入 API Token（在 Vikunja 的 Settings → API Tokens 创建）。".into());
        };

        let new_account_key = account_key_from_report(report);
        if let Some(inst) = &existing {
            if !token_input.is_empty() {
                if let (Some(old_key), Some(new_key)) = (&inst.account_key, &new_account_key) {
                    if old_key != new_key {
                        return Err(
                            "新令牌属于其他 Vikunja 账号，未替换当前实例的令牌。请确认账号一致后再试。"
                                .into(),
                        );
                    }
                }
            }
        }

        if !same_active && self.active_instance_id.is_some() {
            let busy = self.timer.is_running()
                || self.timer.is_away_or_review()
                || self
                    .journal
                    .as_ref()
                    .map(|j| {
                        j.lock()
                            .map(|g| g.has_unsettled().unwrap_or(false))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false)
                || matches!(self.sync.state, SyncState::Pending | SyncState::Conflict);
            if busy {
                return Err(
                    "当前实例仍有进行中的计时、待确认的空闲记录或待同步操作，请先处理后再切换实例。"
                        .into(),
                );
            }
        }

        let mut new_config = self.config.clone();
        let old_refs: HashSet<String> = self
            .config
            .instances
            .values()
            .map(|i| i.credential_ref.clone())
            .collect();
        let instance_id: String;
        let mut written_ref: Option<String> = None;
        let mut new_credential_written = false;
        if let Some(mut inst) = existing {
            inst.scope = draft.scope.clone();
            inst.allow_loopback_http = draft.allow_loopback_http;
            if let Some(key) = new_account_key.clone() {
                inst.account_key = Some(key);
            }
            if !token_input.is_empty() {
                self.credentials
                    .write(&inst.credential_ref, token.expose())
                    .map_err(|e| format!("保存令牌到 Windows 凭据管理器失败：{e}"))?;
                written_ref = Some(inst.credential_ref.clone());
                new_credential_written = true;
            }
            instance_id = inst.instance_id.clone();
            new_config.instances.insert(instance_id.clone(), inst);
        } else {
            let inst = new_config.new_instance(&api_url, draft.allow_loopback_http);
            self.credentials
                .write(&inst.credential_ref, token.expose())
                .map_err(|e| format!("保存令牌到 Windows 凭据管理器失败：{e}"))?;
            written_ref = Some(inst.credential_ref.clone());
            new_credential_written = true;
            instance_id = inst.instance_id.clone();
            if let Some(stored) = new_config.instances.get_mut(&instance_id) {
                stored.scope = draft.scope.clone();
                stored.account_key = new_account_key.clone();
            }
        }
        new_config.active_instance = Some(instance_id.clone());
        new_config.window.always_on_top = draft.always_on_top;
        new_config.window.remember_position = draft.remember_position;
        new_config.idle = IdlePrefs {
            enabled: draft.idle_enabled,
            threshold_minutes: draft.idle_threshold_minutes,
            pause_on_lock: draft.pause_on_lock,
            pause_on_sleep: draft.pause_on_sleep,
        };
        new_config.appearance.theme = draft.theme;

        if let Err(err) = new_config.save_atomic(&self.config_path) {
            if new_credential_written {
                if let Some(cref) = &written_ref {
                    let _ = self.credentials.delete(cref);
                }
            }
            return Err(format!("保存配置失败，旧配置保持不变：{err}"));
        }
        // Success: remove credentials that are no longer referenced.
        let new_refs: HashSet<String> = new_config
            .instances
            .values()
            .map(|i| i.credential_ref.clone())
            .collect();
        for old in old_refs.difference(&new_refs) {
            let _ = self.credentials.delete(old);
        }

        self.config = new_config;
        let old_light = theme::is_light();
        let new_light = theme::apply_mode(self.config.appearance.theme);
        if old_light != new_light {
            cx.refresh_windows();
        }
        let Some(inst) = self.config.instances.get(&instance_id).cloned() else {
            return Err("保存后找不到实例配置。".into());
        };
        let switching =
            self.active_instance_id.as_deref() != Some(instance_id.as_str()) || self.journal.is_none();
        self.active_instance_id = Some(instance_id.clone());
        self.token = Some(token.clone());
        self.configured = true;
        self.notice = None;

        let conn = InstanceConnection {
            instance_id: instance_id.clone(),
            api_url: inst.api_url.clone(),
            allow_loopback_http: inst.allow_loopback_http,
            owner_id: inst.owner_id.clone(),
            token,
        };

        if switching {
            self.close_picker(cx);
            self.open_conflict = None;
            self.pending_keep = None;
            self.uncertain = None;
            self.parked_uncertain = None;
            self.message_dialog = None;
            self.exit_dialog_open = false;
            self.close_dialog_if_idle(cx);
            match open_journal_at(&self.data_dir, &instance_id) {
                Ok(arc) => {
                    self.catalog = load_catalog_cache(&arc);
                    let now = platform::now();
                    let snapshot = arc
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .load_timer_snapshot()
                        .ok()
                        .flatten();
                    let mut timer = snapshot
                        .as_ref()
                        .map(|s| Timer::from_snapshot(s, now))
                        .unwrap_or_default();
                    if timer.parent().is_none() && timer.selected_id().is_none() {
                        if let Some(last) = inst.last_selected {
                            if let Some(task_ref) = self.catalog.task_ref_by_id(last) {
                                let _ = timer.handle(Action::Select(last), now, Some(task_ref));
                            }
                        }
                    }
                    self.timer = timer;
                    self.review_decision_version = 0;
                    self.review_continue_after = false;
                    self.pending_continue = None;
                    self.continue_prompt_pending = false;
                    self.pending_intent = None;
                    self.manual_review = self.timer.is_away();
                    self.sync = SyncInfo::default();
                    if let Some(worker) = &self.worker {
                        worker.send(WorkerCommand::Configure {
                            conn: Some(conn),
                            journal: arc.clone(),
                        });
                    }
                    self.journal = Some(arc);
                }
                Err(err) => {
                    self.journal = None;
                    self.notice = Some(format!("打开新实例日志失败：{err}"));
                }
            }
            self.send_check_active(CheckPurpose::Startup, cx);
            if let Some(worker) = &self.worker {
                worker.send(WorkerCommand::Retry);
            }
            self.request_catalog_refresh(cx);
        } else {
            // Same instance: keep timer/catalog, rebuild the HTTP client (new
            // token) and retry pending operations.
            if let Some(journal) = self.journal.clone() {
                if let Some(worker) = &self.worker {
                    worker.send(WorkerCommand::Configure {
                        conn: Some(conn),
                        journal,
                    });
                    worker.send(WorkerCommand::Retry);
                }
            }
            if self.sync.state == SyncState::Clean {
                self.request_catalog_refresh(cx);
            }
        }
        self.apply_topmost(cx);
        cx.notify();
        Ok(())
    }
}

pub fn account_key_from_report(report: &ConnectionReport) -> Option<String> {
    let user = report.user.as_ref()?;
    match (user.id, user.username.as_ref()) {
        (Some(id), Some(name)) => Some(format!("{id}:{name}")),
        (Some(id), None) => Some(format!("{id}:")),
        (None, Some(name)) => Some(format!("?:{name}")),
        (None, None) => None,
    }
}
