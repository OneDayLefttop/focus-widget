//! Settings window: connection, token, search scope and window preferences.
//!
//! The form edits a draft (`SettingsDraft`) that is separate from the active
//! configuration. Saving requires a fresh, successful read-only connection
//! test for the exact URL/token currently in the form.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AppContext, Bounds, Context, Entity, FocusHandle, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseUpEvent, Pixels, Render, Window, canvas, div, prelude::*, px, rgb,
};

use crate::api::client::{
    ApiError, ConnectionReport, normalize_api_url,
};
use crate::app::AppState;
use crate::secret::SecretString;
use crate::storage::config::{IdlePrefs, SearchScope, ThemeMode};
use crate::ui::icons;
use crate::ui::menu::{MenuAction, menu_height};
use crate::ui::text_input::{TextInput, TextInputEvent};
use crate::ui::theme;

#[derive(Clone, Debug)]
pub struct SettingsDraft {
    pub url: String,
    pub token: String,
    pub allow_loopback_http: bool,
    pub scope: SearchScope,
    pub always_on_top: bool,
    pub remember_position: bool,
    pub clear_saved_token: bool,
    pub idle_enabled: bool,
    pub idle_threshold_minutes: u32,
    pub pause_on_lock: bool,
    pub pause_on_sleep: bool,
    pub theme: ThemeMode,
}

impl Default for SettingsDraft {
    fn default() -> Self {
        Self {
            url: String::new(),
            token: String::new(),
            allow_loopback_http: false,
            scope: SearchScope::default(),
            always_on_top: true,
            remember_position: true,
            clear_saved_token: false,
            idle_enabled: true,
            idle_threshold_minutes: 5,
            pause_on_lock: true,
            pause_on_sleep: true,
            theme: ThemeMode::System,
        }
    }
}

#[derive(Clone, Debug)]
struct TestRun {
    request_id: u64,
    url: String,
    token: String,
    allow_loopback_http: bool,
    cleared: bool,
}

pub struct SettingsView {
    state: Entity<AppState>,
    draft: SettingsDraft,
    url_input: Entity<TextInput>,
    token_input: Entity<TextInput>,
    focus_handle: FocusHandle,
    /// Saved token for the URL currently in the form, if any.
    saved_token: Option<(String, SecretString)>,
    test: Option<TestRun>,
    error: Option<String>,
    confirm_clear: bool,
    /// Last rendered bounds of the search-scope combo box, used to anchor its
    /// dropdown window to the control instead of to the mouse position.
    scope_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

fn lookup_saved_token(
    state: &AppState,
    url: &str,
    allow_http: bool,
) -> Option<(String, SecretString)> {
    let api = normalize_api_url(url, allow_http).ok()?;
    let inst = state.config.find_instance_by_url(api.as_str())?;
    let secret = state.credentials.read(&inst.credential_ref).ok()??;
    if secret.trim().is_empty() {
        return None;
    }
    Some((inst.credential_ref.clone(), SecretString::new(secret)))
}

fn report_error_detail(report: &ConnectionReport) -> Option<String> {
    if !report.url_ok {
        return report
            .projects
            .as_ref()
            .and_then(|r| r.as_ref().err())
            .map(|e| e.to_string());
    }
    if let Some(Err(err)) = &report.projects {
        if !matches!(err, ApiError::Unauthorized) {
            return Some(err.to_string());
        }
    }
    if !report.auth_ok {
        return Some(ApiError::Unauthorized.to_string());
    }
    match &report.projects {
        Some(Err(err)) => return Some(err.to_string()),
        None => return Some("未取得项目读取结果。".into()),
        _ => {}
    }
    match &report.tasks {
        Some(Err(err)) => return Some(err.to_string()),
        None => return Some("未取得任务读取结果。".into()),
        _ => {}
    }
    None
}

fn scope_summary(scope: &SearchScope) -> String {
    if scope.all {
        "全部可访问项目".into()
    } else if scope.project_ids.is_empty() {
        "未选择项目（不会显示候选任务）".into()
    } else {
        format!("已指定 {} 个项目", scope.project_ids.len())
    }
}

fn field_label(text: &str) -> impl IntoElement {
    div()
        .text_size(px(12.0))
        .line_height(px(16.0))
        .text_color(rgb(theme::text_muted()))
        .child(text.to_string())
}

fn helper_text(text: impl Into<String>, color: u32) -> impl IntoElement {
    div()
        .text_size(px(11.0))
        .line_height(px(15.0))
        .text_color(rgb(color))
        .child(text.into())
}

impl SettingsView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (draft, saved_token) = {
            let s = state.read(cx);
            let inst = s.active_instance();
            let draft = SettingsDraft {
                url: inst.map(|i| i.api_url.clone()).unwrap_or_default(),
                token: String::new(),
                allow_loopback_http: inst.map(|i| i.allow_loopback_http).unwrap_or(false),
                scope: inst.map(|i| i.scope.clone()).unwrap_or_default(),
                always_on_top: s.config.window.always_on_top,
                remember_position: s.config.window.remember_position,
                clear_saved_token: false,
                idle_enabled: s.config.idle.enabled,
                idle_threshold_minutes: s.config.idle.threshold_minutes,
                pause_on_lock: s.config.idle.pause_on_lock,
                pause_on_sleep: s.config.idle.pause_on_sleep,
                theme: s.config.appearance.theme,
            };
            let saved = lookup_saved_token(s, &draft.url, draft.allow_loopback_http);
            (draft, saved)
        };

        let url_input = cx.new(|cx| {
            TextInput::new("https://tasks.example.org 或 …/api/v2", false, cx)
        });
        let token_input = cx.new(|cx| TextInput::new("API Token（tk_…）", true, cx));

        if !draft.url.is_empty() {
            let url_text = draft.url.clone();
            url_input.update(cx, |inp, cx| inp.set_content_silent(url_text, cx));
        }

        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);

        cx
            .subscribe(&url_input, |this, _input, _event: &TextInputEvent, cx| {
                this.on_url_changed(cx);
            })
            .detach();
        cx.subscribe(&token_input, |this, _input, _event: &TextInputEvent, cx| {
            this.on_token_changed(cx);
        })
        .detach();
        cx.observe(&state, |_, _, cx| cx.notify()).detach();

        let close_state = state.clone();
        window.on_window_should_close(cx, move |_window, cx| {
            let _ = close_state.update(cx, |s, cx| s.on_settings_closed(cx));
            true
        });

        Self {
            state,
            draft,
            url_input,
            token_input,
            focus_handle,
            saved_token,
            test: None,
            error: None,
            confirm_clear: false,
            scope_bounds: Rc::new(Cell::new(None)),
        }
    }

    fn refresh_saved_token(&mut self, cx: &mut Context<Self>) {
        let saved = {
            let state = self.state.read(cx);
            lookup_saved_token(state, &self.draft.url, self.draft.allow_loopback_http)
        };
        self.saved_token = saved;
    }

    fn on_url_changed(&mut self, cx: &mut Context<Self>) {
        let text = self.url_input.read(cx).content().to_string();
        if text == self.draft.url {
            return;
        }
        self.draft.url = text;
        // Changing the address must clear token input and never send the old
        // token to the new address.
        if !self.draft.token.is_empty() || !self.token_input.read(cx).content().is_empty() {
            self.draft.token.clear();
            self.token_input
                .update(cx, |input, cx| input.set_content_silent("", cx));
        }
        self.draft.clear_saved_token = false;
        self.confirm_clear = false;
        self.error = None;
        self.test = None;
        self.refresh_saved_token(cx);
        cx.notify();
    }

    fn on_token_changed(&mut self, cx: &mut Context<Self>) {
        let text = self.token_input.read(cx).content().to_string();
        if text == self.draft.token {
            return;
        }
        self.draft.token = text;
        if !self.draft.token.trim().is_empty() {
            self.draft.clear_saved_token = false;
        }
        self.error = None;
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key.as_str() == "escape" {
            self.close_window(window, cx);
        }
    }

    fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let _ = state.update(cx, |s, cx| s.on_settings_closed(cx));
        window.remove_window();
    }

    fn toggle_allow_http(&mut self, cx: &mut Context<Self>) {
        self.draft.allow_loopback_http = !self.draft.allow_loopback_http;
        self.error = None;
        self.refresh_saved_token(cx);
        cx.notify();
    }

    fn toggle_always_on_top(&mut self, cx: &mut Context<Self>) {
        self.draft.always_on_top = !self.draft.always_on_top;
        cx.notify();
    }

    fn toggle_remember_position(&mut self, cx: &mut Context<Self>) {
        self.draft.remember_position = !self.draft.remember_position;
        cx.notify();
    }

    fn toggle_idle_enabled(&mut self, cx: &mut Context<Self>) {
        self.draft.idle_enabled = !self.draft.idle_enabled;
        cx.notify();
    }

    fn toggle_pause_on_lock(&mut self, cx: &mut Context<Self>) {
        self.draft.pause_on_lock = !self.draft.pause_on_lock;
        cx.notify();
    }

    fn toggle_pause_on_sleep(&mut self, cx: &mut Context<Self>) {
        self.draft.pause_on_sleep = !self.draft.pause_on_sleep;
        cx.notify();
    }

    fn cycle_idle_threshold(&mut self, cx: &mut Context<Self>) {
        let options = IdlePrefs::THRESHOLD_OPTIONS;
        let current = options
            .iter()
            .position(|m| *m == self.draft.idle_threshold_minutes)
            .unwrap_or(0);
        let next = options[(current + 1) % options.len()];
        self.draft.idle_threshold_minutes = next;
        cx.notify();
    }

    fn set_theme(&mut self, theme: ThemeMode, cx: &mut Context<Self>) {
        self.draft.theme = theme;
        cx.notify();
    }

    fn start_test(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        self.confirm_clear = false;
        if self.test_pending(cx) {
            return;
        }
        let url = self.draft.url.trim().to_string();
        if url.is_empty() {
            self.error = Some("请输入 Vikunja API URL，例如 https://tasks.example.org。".into());
            cx.notify();
            return;
        }
        let token = if !self.draft.token.trim().is_empty() {
            Some(SecretString::new(self.draft.token.trim().to_string()))
        } else if !self.draft.clear_saved_token {
            self.saved_token.as_ref().map(|(_, token)| token.clone())
        } else {
            None
        };
        let Some(token) = token else {
            self.error = Some(
                "请输入 API Token（在 Vikunja 的 Settings → API Tokens 创建）。".into(),
            );
            cx.notify();
            return;
        };
        let allow_http = self.draft.allow_loopback_http;
        let state = self.state.clone();
        let url_for_request = url;
        let request_id = state.update(cx, |s, _| {
            s.request_test_connection(url_for_request, token, allow_http)
        });
        self.test = Some(TestRun {
            request_id,
            url: self.draft.url.clone(),
            token: self.draft.token.clone(),
            allow_loopback_http: allow_http,
            cleared: self.draft.clear_saved_token,
        });
        cx.notify();
    }

    fn test_matches(&self, run: &TestRun) -> bool {
        run.url == self.draft.url
            && run.token == self.draft.token
            && run.allow_loopback_http == self.draft.allow_loopback_http
            && run.cleared == self.draft.clear_saved_token
    }

    fn fresh_report<'a>(&self, state: &'a AppState) -> Option<&'a ConnectionReport> {
        let run = self.test.as_ref()?;
        if !self.test_matches(run) {
            return None;
        }
        state.connection_results.get(&run.request_id)
    }

    fn test_pending(&self, cx: &Context<Self>) -> bool {
        let state = self.state.read(cx);
        match &self.test {
            Some(run) if self.test_matches(run) => {
                !state.connection_results.contains_key(&run.request_id)
            }
            _ => false,
        }
    }

    fn confirm_clear_token(&mut self, cx: &mut Context<Self>) {
        self.draft.clear_saved_token = true;
        self.confirm_clear = false;
        self.draft.token.clear();
        self.token_input
            .update(cx, |input, cx| input.set_content_silent("", cx));
        self.test = None;
        self.error = None;
        cx.notify();
    }

    fn open_scope_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state_entity = self.state.clone();
        let view = cx.entity();
        let (projects, current) = {
            let s = self.state.read(cx);
            (s.catalog.projects.clone(), self.draft.scope.clone())
        };
        let mut items: Vec<MenuAction> = Vec::new();
        {
            let view = view.clone();
            let checked = current.all;
            items.push(MenuAction {
                label: "全部可访问项目".into(),
                shortcut: None,
                icon: None,
                checked,
                disabled: false,
                danger: false,
                separator_before: false,
                on_click: Box::new(move |_window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.draft.scope.all = true;
                        this.error = None;
                        cx.notify();
                    });
                }),
            });
        }
        for project in projects {
            let id = project.id;
            let title = project.title.clone();
            let checked = !current.all && current.project_ids.contains(&id);
            let view = view.clone();
            items.push(MenuAction {
                label: title,
                shortcut: None,
                icon: None,
                checked,
                disabled: false,
                danger: false,
                separator_before: false,
                on_click: Box::new(move |_window, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.draft.scope.all = false;
                        if let Some(pos) = this.draft.scope.project_ids.iter().position(|p| *p == id)
                        {
                            this.draft.scope.project_ids.remove(pos);
                        } else {
                            this.draft.scope.project_ids.push(id);
                        }
                        this.error = None;
                        cx.notify();
                    });
                }),
            });
        }
        let width = 280.0;
        let height = menu_height(&items);
        let owner = window.window_handle();
        let hwnd = crate::platform::hwnd_of(window);
        // Anchor under the combo's rendered bounds so the dropdown follows
        // the control when the form scrolls and never depends on where inside
        // the control the mouse was clicked.
        let (anchor_x, anchor_y) = self
            .scope_bounds
            .get()
            .map(|bounds| {
                (
                    f32::from(bounds.origin.x),
                    f32::from(bounds.origin.y) + f32::from(bounds.size.height) + 4.0,
                )
            })
            .unwrap_or((20.0, 160.0));
        let placement = hwnd.and_then(|hwnd| {
            crate::platform::place_popup_at_local_point(hwnd, anchor_x, anchor_y, width, height)
        });
        let (x, y) = placement.map(|p| (p.x, p.y)).unwrap_or((anchor_x, anchor_y));
        let _ = state_entity.update(cx, |s, cx| {
            s.open_menu_window(items, Some(owner), x, y, width, height, cx)
        });
    }

    fn report_view(
        &self,
        state: &AppState,
    ) -> (String, u32, Option<String>, bool) {
        if let Some(run) = &self.test {
            if !self.test_matches(run) {
                return (
                    "配置已修改，请重新测试连接。".into(),
                    theme::warn(),
                    None,
                    false,
                );
            }
            if let Some(report) = state.connection_results.get(&run.request_id) {
                let ok = report.is_success();
                let color = if ok { theme::accent() } else { theme::danger() };
                let detail = if ok {
                    Some("读取通过不代表 Token 具有写入权限。".into())
                } else {
                    report_error_detail(report)
                };
                return (report.summary(), color, detail, ok);
            }
            return ("正在测试连接…".into(), theme::text_muted(), None, false);
        }
        (
            "保存前需要先测试连接。".into(),
            theme::text_dim(),
            None,
            false,
        )
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        let state = self.state.clone();
        let draft = self.draft.clone();
        let (report, healthy) = {
            let s = state.read(cx);
            let result = self.report_view(s);
            let report = self.fresh_report(s).cloned();
            (report, result.3)
        };
        let prefs_only = {
            let s = state.read(cx);
            s.can_save_local_preferences(&draft)
        };
        if prefs_only {
            let result = state.update(cx, |s, cx| s.save_local_preferences(&draft, cx));
            match result {
                Ok(()) => {
                    let _ = state.update(cx, |s, cx| s.on_settings_closed(cx));
                    window.remove_window();
                }
                Err(err) => {
                    self.error = Some(err);
                    cx.notify();
                }
            }
            return;
        }
        let Some(report) = report else {
            self.error = Some("请先点击“测试连接”，待连接通过后再保存。".into());
            cx.notify();
            return;
        };
        if !healthy || !report.is_success() {
            self.error = Some("连接校验尚未通过，无法保存。请修正后重新测试连接。".into());
            cx.notify();
            return;
        }
        if draft.clear_saved_token && draft.token.trim().is_empty() {
            self.error = Some("已清除已保存的令牌，请输入新的 API Token 后再保存。".into());
            cx.notify();
            return;
        }
        let result = state.update(cx, |s, cx| s.save_settings(&draft, &report, cx));
        match result {
            Ok(()) => {
                let _ = state.update(cx, |s, cx| s.on_settings_closed(cx));
                window.remove_window();
            }
            Err(err) => {
                self.error = Some(err);
                cx.notify();
            }
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (report_text, report_color, report_detail, _) = {
            let s = self.state.read(cx);
            self.report_view(s)
        };
        let pending = self.test_pending(cx);
        let saved_exists = self.saved_token.is_some() && !self.draft.clear_saved_token;
        let saved_hint = if self.draft.clear_saved_token {
            "已清除已保存的令牌；请输入新的 API Token。".to_string()
        } else if let Some((_, token)) = &self.saved_token {
            if token.is_empty() {
                "凭据保存在 Windows 凭据管理器中。".to_string()
            } else {
                "已保存（留空保持不变）".to_string()
            }
        } else {
            "凭据保存在 Windows 凭据管理器中".to_string()
        };
        let saved_hint_color = if self.draft.clear_saved_token {
            theme::warn()
        } else {
            theme::text_dim()
        };

        // The settings page keeps the system title bar, so no custom header.

        // ---- URL --------------------------------------------------------
        let url_field = div()
            .h(px(36.0))
            .w_full()
            .px(px(10.0))
            .flex()
            .items_center()
            .rounded(px(8.0))
            .bg(rgb(theme::input_bg()))
            .border_1()
            .border_color(rgb(theme::border()))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(14.0))
                    .text_color(rgb(theme::text()))
                    .child(self.url_input.clone()),
            );

        let allow_http_row = div()
            .id("allow-http-row")
            .flex()
            .items_center()
            .gap(px(8.0))
            .h(px(22.0))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| this.toggle_allow_http(cx)),
            )
            .child(
                div()
                    .size(px(14.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(3.0))
                    .border_1()
                    .border_color(rgb(if self.draft.allow_loopback_http {
                        theme::accent()
                    } else {
                        theme::border()
                    }))
                    .bg(rgb(if self.draft.allow_loopback_http {
                        theme::accent()
                    } else {
                        theme::input_bg()
                    }))
                    .children(self.draft.allow_loopback_http.then(|| {
                        icons::icon(icons::CHECK, 12.0, theme::on_accent())
                    })),
            )
            .child(helper_text(
                "允许本机回环 HTTP（仅 localhost、127.0.0.1、::1，开发用途）",
                theme::text_muted(),
            ));

        let url_block = div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(field_label("Vikunja API URL"))
            .child(url_field)
            .child(helper_text(
                "可填写站点地址或完整 API v2 地址，应用会自动补全 /api/v2。",
                theme::text_dim(),
            ))
            .child(allow_http_row);

        // ---- token ------------------------------------------------------
        let reveal_button = div()
            .id("token-reveal")
            .size(px(26.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .aria_label("按住预览令牌")
            .child(icons::icon(icons::EYE, 16.0, theme::text_muted()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.token_input
                        .update(cx, |input, cx| input.set_reveal(true, cx));
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    this.token_input
                        .update(cx, |input, cx| input.set_reveal(false, cx));
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _window, cx| {
                    this.token_input
                        .update(cx, |input, cx| input.set_reveal(false, cx));
                }),
            );

        let token_field = div()
            .h(px(36.0))
            .w_full()
            .pl(px(10.0))
            .pr(px(4.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .rounded(px(8.0))
            .bg(rgb(theme::input_bg()))
            .border_1()
            .border_color(rgb(theme::border()))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(14.0))
                    .text_color(rgb(theme::text()))
                    .child(self.token_input.clone()),
            )
            .child(reveal_button);

        let mut token_hint_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .min_h(px(18.0))
            .child(helper_text(saved_hint, saved_hint_color));
        if saved_exists {
            let clear_control: gpui::AnyElement = if self.confirm_clear {
                div()
                    .id("token-clear-actions")
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("token-clear-cancel")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(rgb(theme::text_muted()))
                            .hover(|s| s.bg(rgb(theme::surface())))
                            .child("取消")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    this.confirm_clear = false;
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        div()
                            .id("token-clear-confirm")
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(rgb(theme::danger()))
                            .hover(|s| s.bg(rgb(theme::surface())))
                            .child("确认清除")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                                    this.confirm_clear_token(cx);
                                }),
                            ),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("token-clear")
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(rgb(theme::text_muted()))
                    .hover(|s| s.bg(rgb(theme::surface())))
                    .child("清除已保存的令牌…")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                            this.confirm_clear = true;
                            cx.notify();
                        }),
                    )
                    .into_any_element()
            };
            token_hint_row = token_hint_row.child(clear_control);
        }

        let token_block = div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(field_label("API Token"))
            .child(token_field)
            .child(token_hint_row);

        // ---- connection test -------------------------------------------
        let test_button = div()
            .id("test-connection")
            .h(px(34.0))
            .px(px(14.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .bg(rgb(if pending { theme::surface() } else { theme::surface() }))
            .hover(|s| s.bg(rgb(theme::surface_hover())))
            .cursor_pointer()
            .text_size(px(13.0))
            .text_color(rgb(if pending { theme::text_dim() } else { theme::text() }))
            .child(if pending { "测试中…" } else { "测试连接" })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| this.start_test(cx)),
            );

        let mut connection_left = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .line_height(px(16.0))
                    .text_color(rgb(report_color))
                    .child(report_text),
            );
        if let Some(detail) = report_detail {
            connection_left = connection_left.child(helper_text(detail, theme::text_dim()));
        }

        let connection_row = div()
            .flex()
            .items_center()
            .gap(px(10.0))
            .min_h(px(38.0))
            .child(connection_left)
            .child(test_button);

        // ---- search scope ----------------------------------------------
        let scope_bounds = self.scope_bounds.clone();
        let scope_combo = div()
            .id("scope-combo")
            .relative()
            .h(px(36.0))
            .w_full()
            .rounded(px(8.0))
            .bg(rgb(theme::input_bg()))
            .border_1()
            .border_color(rgb(theme::border()))
            .cursor_pointer()
            .hover(|s| s.border_color(rgb(theme::accent())))
            .child(
                canvas(
                    move |bounds, _window, _cx| {
                        scope_bounds.set(Some(bounds));
                    },
                    |_bounds, _state, _window, _cx| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .child(
                div()
                    .size_full()
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(14.0))
                            .text_color(rgb(theme::text()))
                            .child(scope_summary(&self.draft.scope)),
                    )
                    .child(icons::icon(icons::CHEVRON_DOWN, 16.0, theme::text_muted())),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.open_scope_menu(window, cx);
                }),
            );

        let scope_block = div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(field_label("任务搜索范围（只影响候选任务，不中断当前计时）"))
            .child(scope_combo);

        // ---- window preferences ----------------------------------------
        let toggle_switch = |checked: bool| {
            let knob = div()
                .size(px(16.0))
                .flex_none()
                .rounded(px(8.0))
                .bg(rgb(if checked { theme::on_accent() } else { theme::text_muted() }));
            let track = div()
                .w(px(38.0))
                .h(px(22.0))
                .flex_none()
                .px(px(3.0))
                .flex()
                .items_center()
                .rounded(px(11.0))
                .bg(rgb(if checked { theme::accent() } else { theme::surface() }));
            if checked {
                track.child(div().flex_1()).child(knob)
            } else {
                track.child(knob).child(div().flex_1())
            }
        };

        let topmost_row = div()
            .id("toggle-topmost")
            .h(px(30.0))
            .flex()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(rgb(theme::text()))
                    .child("始终置顶"),
            )
            .child(toggle_switch(self.draft.always_on_top))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.toggle_always_on_top(cx)
                }),
            );

        let remember_row = div()
            .id("toggle-remember")
            .h(px(30.0))
            .flex()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(rgb(theme::text()))
                    .child("记住上次窗口位置"),
            )
            .child(toggle_switch(self.draft.remember_position))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.toggle_remember_position(cx)
                }),
            );

        // ---- 计时 → 空闲检测 ---------------------------------------------
        let idle_enabled_row = div()
            .id("toggle-idle-enabled")
            .h(px(30.0))
            .flex()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(rgb(theme::text()))
                    .child("启用空闲检测"),
            )
            .child(toggle_switch(self.draft.idle_enabled))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.toggle_idle_enabled(cx)
                }),
            );

        let threshold_row = div()
            .id("idle-threshold")
            .h(px(30.0))
            .flex()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(rgb(theme::text()))
                    .child("空闲阈值"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(13.0))
                    .text_color(rgb(theme::accent()))
                    .child(format!("{} 分钟", self.draft.idle_threshold_minutes))
                    .child(icons::icon(icons::CHEVRON_DOWN, 14.0, theme::text_muted())),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.cycle_idle_threshold(cx)
                }),
            );

        let pause_lock_row = div()
            .id("toggle-pause-lock")
            .h(px(30.0))
            .flex()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(rgb(theme::text()))
                    .child("锁屏时立即暂停"),
            )
            .child(toggle_switch(self.draft.pause_on_lock))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.toggle_pause_on_lock(cx)
                }),
            );

        let pause_sleep_row = div()
            .id("toggle-pause-sleep")
            .h(px(30.0))
            .flex()
            .items_center()
            .justify_between()
            .cursor_pointer()
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(rgb(theme::text()))
                    .child("休眠时立即暂停"),
            )
            .child(toggle_switch(self.draft.pause_on_sleep))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _window, cx| {
                    this.toggle_pause_on_sleep(cx)
                }),
            );

        let idle_section = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(field_label("计时 → 空闲检测"))
            .child(idle_enabled_row)
            .child(threshold_row)
            .child(pause_lock_row)
            .child(pause_sleep_row)
            .child(helper_text(
                "默认每 10 秒采样，离开后每 2 秒检查返回。常驻条退出后无法检测空闲。",
                theme::text_dim(),
            ));

        // ---- appearance ------------------------------------------------
        let theme_options = [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark];
        let theme_buttons = theme_options
            .iter()
            .enumerate()
            .map(|(index, mode)| {
                let mode = *mode;
                let selected = self.draft.theme == mode;
                let bg = if selected {
                    theme::accent()
                } else {
                    theme::surface()
                };
                let fg = if selected {
                    theme::on_accent()
                } else {
                    theme::text()
                };
                div()
                    .id(("theme-option", index))
                    .h(px(32.0))
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(8.0))
                    .bg(rgb(bg))
                    .cursor_pointer()
                    .text_size(px(13.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(fg))
                    .hover(move |style| {
                        if selected {
                            style
                        } else {
                            style.bg(rgb(theme::surface_hover()))
                        }
                    })
                    .child(mode.label())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                            this.set_theme(mode, cx);
                        }),
                    )
            });
        let appearance_row = div()
            .id("theme-selector")
            .flex()
            .items_center()
            .gap(px(6.0))
            .children(theme_buttons);
        let appearance_section = div()
            .flex()
            .flex_col()
            .gap(px(5.0))
            .child(field_label("外观"))
            .child(appearance_row)
            .child(helper_text(
                "跟随系统时使用 Windows 应用主题；仅切换配色，不改变布局。",
                theme::text_dim(),
            ));

        // ---- footer -----------------------------------------------------
        let cancel_button = div()
            .id("settings-cancel")
            .h(px(36.0))
            .px(px(18.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .bg(rgb(theme::surface()))
            .hover(|s| s.bg(rgb(theme::surface_hover())))
            .cursor_pointer()
            .text_size(px(13.0))
            .text_color(rgb(theme::text()))
            .child("取消")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    this.close_window(window, cx);
                }),
            );

        let save_button = div()
            .id("settings-save")
            .h(px(36.0))
            .px(px(18.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .bg(rgb(theme::accent()))
            .hover(|s| s.bg(rgb(theme::accent_hover())))
            .cursor_pointer()
            .text_size(px(13.0))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(rgb(theme::on_accent()))
            .child("保存设置")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| this.save(window, cx)),
            );

        let mut body = div()
            .id("settings-body")
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .px(px(20.0))
            .pt(px(12.0))
            .pb(px(10.0))
            .overflow_y_scroll()
            .child(url_block)
            .child(token_block)
            .child(connection_row)
            .child(div().h(px(1.0)).w_full().bg(rgb(theme::border())))
            .child(scope_block)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(topmost_row)
                    .child(remember_row),
            )
            .child(div().h(px(1.0)).w_full().bg(rgb(theme::border())))
            .child(idle_section)
            .child(div().h(px(1.0)).w_full().bg(rgb(theme::border())))
            .child(appearance_section);
        if let Some(error) = &self.error {
            body = body.child(
                div()
                    .text_size(px(12.0))
                    .line_height(px(16.0))
                    .text_color(rgb(theme::danger()))
                    .child(error.clone()),
            );
        }

        let footer = div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(10.0))
            .h(px(52.0))
            .px(px(20.0))
            .pb(px(8.0))
            .child(cancel_button)
            .child(save_button);

        div()
            .id("settings-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme::bar_bg()))
            .font_family(theme::FONT_UI)
            .text_size(px(14.0))
            .text_color(rgb(theme::text()))
            .key_context("Settings")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(body)
            .child(footer)
    }
}
