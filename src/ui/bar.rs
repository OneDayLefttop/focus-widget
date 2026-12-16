//! The always-on-top resident timer bar (410 x 56 logical px).

use std::time::Duration;

use gpui::{
    AppContext, Context, Entity, FocusHandle, FontWeight, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, Render, Window, WindowControlArea, div, prelude::*, px, rgb,
};

use crate::app::{AppState, BAR_HEIGHT, BAR_WIDTH};
use crate::domain::timer::{SyncState, format_hms};
use crate::platform;
use crate::ui::icons;
use crate::ui::theme;

pub struct BarView {
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    tick_running: bool,
}

struct BarTooltip {
    lines: Vec<(String, u32)>,
}

impl Render for BarTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .px(px(10.0))
            .py(px(8.0))
            .max_w(px(340.0))
            .bg(rgb(theme::TOOLTIP_BG))
            .border_1()
            .border_color(rgb(theme::BORDER))
            .rounded(px(8.0))
            .font_family(theme::FONT_UI)
            .text_size(px(12.0))
            .text_color(rgb(theme::TEXT))
            .children(self.lines.iter().map(|(line, color)| {
                div().text_color(rgb(*color)).child(line.clone())
            }))
    }
}

impl BarView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&state, |_, _, cx| cx.notify()).detach();

        let state_bounds = state.clone();
        cx.observe_window_bounds(window, move |_this, window, cx| {
            let bounds = window.bounds();
            let _ = state_bounds.update(cx, |s, cx| {
                s.on_bar_bounds_changed(&bounds, cx);
            });
        })
        .detach();

        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                window.focus(&this.focus_handle, cx);
                let state = this.state.clone();
                let _ = state.update(cx, |s, cx| s.on_bar_activated(cx));
            }
        })
        .detach();

        let close_state = state.clone();
        window.on_window_should_close(cx, move |_window, cx| {
            let _ = close_state.update(cx, |s, cx| s.request_exit(cx));
            false
        });

        Self {
            state,
            focus_handle: cx.focus_handle(),
            tick_running: false,
        }
    }

    fn ensure_tick(&mut self, cx: &mut Context<Self>) {
        if self.tick_running {
            return;
        }
        self.tick_running = true;
        let state = self.state.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let still = state.update(cx, |s, cx| {
                    s.tick(cx);
                    cx.notify();
                    s.timer.is_running()
                });
                let updated = this.update(cx, |view, cx| {
                    if still {
                        cx.notify();
                    } else {
                        view.tick_running = false;
                    }
                });
                if updated.is_err() || !still {
                    break;
                }
            }
        })
        .detach();
    }

    fn on_right_click(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.state.clone();
        let x = event.position.x.as_f32();
        let y = event.position.y.as_f32();
        let _ = state.update(cx, |s, cx| s.open_bar_menu(x, y, cx));
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let ctrl = keystroke.modifiers.control;
        let alt = keystroke.modifiers.alt;
        let shift = keystroke.modifiers.shift;
        let platform_mod = keystroke.modifiers.platform;
        let state = self.state.clone();
        if ctrl && !alt && !platform_mod && key == "k" {
            let _ = state.update(cx, |s, cx| s.open_picker(cx));
        } else if ctrl && !alt && !platform_mod && key == "," {
            let _ = state.update(cx, |s, cx| s.open_settings(cx));
        } else if shift && !ctrl && !alt && key == "f10" {
            let _ = state.update(cx, |s, cx| s.open_bar_menu(16.0, BAR_HEIGHT - 6.0, cx));
        } else if key == "space" && !ctrl && !alt && !shift && !platform_mod {
            let _ = state.update(cx, |s, cx| s.toggle_play(cx));
        }
    }
}

impl Render for BarView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.state.read(cx).timer.is_running() {
            self.ensure_tick(cx);
        }
        let state = self.state.read(cx);
        let now = platform::now();
        let running = state.timer.is_running();
        let paused = state.timer.is_paused();
        let configured = state.configured;
        let parent = state.timer.parent().cloned();
        let sync_state = state.sync.state;
        let sync_message = state.sync.message.clone();
        let notice = state.notice.clone();

        let time_text = format_hms(state.timer.elapsed_ms(now));
        let title: String = if !configured {
            "连接 Vikunja".into()
        } else if let Some(parent) = &parent {
            parent.title.clone()
        } else {
            "选择任务".into()
        };
        let title_color = if !configured || parent.is_none() {
            if !configured { theme::TEXT } else { theme::TEXT_DIM }
        } else {
            theme::TEXT
        };
        let dot_color = if configured {
            parent
                .as_ref()
                .and_then(|p| p.project_color.as_deref())
                .and_then(theme::parse_hex_color)
                .or(Some(theme::TEXT_DIM))
        } else {
            None
        };
        let timer_color = if running {
            theme::ACCENT
        } else if paused {
            theme::WARN
        } else {
            theme::TEXT_MUTED
        };
        let (sync_icon, sync_color, sync_label) = match sync_state {
            SyncState::Clean => (icons::CHECK, theme::OK_DIM, "已同步"),
            SyncState::Sending => (icons::SYNC, theme::ACCENT, "同步中…"),
            SyncState::Pending => (icons::ALERT, theme::WARN, "待重试"),
            SyncState::Conflict => (icons::CONFLICT, theme::DANGER, "冲突，需要处理"),
        };

        let mut tooltip_lines: Vec<(String, u32)> = Vec::new();
        if let Some(parent) = &parent {
            tooltip_lines.push((
                format!("项目：{}", parent.full_project_path()),
                theme::TEXT,
            ));
            tooltip_lines.push((
                format!("任务：{}  {}", parent.title, parent.display_id()),
                theme::TEXT,
            ));
        } else if configured {
            tooltip_lines.push(("尚未选择任务 · 点击此处或按 Ctrl+K 选择".into(), theme::TEXT_MUTED));
        } else {
            tooltip_lines.push(("尚未连接 Vikunja · 点击此处打开设置".into(), theme::TEXT_MUTED));
        }
        tooltip_lines.push((
            "本轮累计：本轮已结束片段之和 + 当前片段经过时间；暂停后再继续会新建一条子任务，累计不中断。"
                .into(),
            theme::TEXT_MUTED,
        ));
        let sync_color_text = match sync_state {
            SyncState::Clean => theme::TEXT_MUTED,
            SyncState::Sending => theme::ACCENT,
            SyncState::Pending => theme::WARN,
            SyncState::Conflict => theme::DANGER,
        };
        tooltip_lines.push((format!("同步：{sync_label}"), sync_color_text));
        if let Some(message) = &sync_message {
            let short: String = message.chars().take(140).collect();
            tooltip_lines.push((format!("　{short}"), theme::TEXT_MUTED));
        }
        if let Some(note) = &notice {
            let short: String = note.chars().take(160).collect();
            tooltip_lines.push((format!("提示：{short}"), theme::WARN));
        }

        let state_entity = self.state.clone();
        let menu_state = state_entity.clone();
        let menu_button = div()
            .id("btn-menu")
            .size(px(32.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::SURFACE)))
            .aria_label("任务选择器")
            .child(icons::icon(icons::MENU, 20.0, theme::TEXT))
            .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                let _ = menu_state.update(cx, |s, cx| s.toggle_picker(cx));
            });

        let click_state = state_entity.clone();
        let title_tip = tooltip_lines.clone();
        let mut title_area = div()
            .id("bar-title")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .items_center()
            .gap(px(6.0))
            .cursor_pointer()
            .tooltip(move |_window, cx| -> gpui::AnyView {
                cx.new(|_| BarTooltip {
                    lines: title_tip.clone(),
                })
                .into()
            })
            .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                let _ = click_state.update(cx, |s, cx| {
                    if s.configured {
                        s.toggle_picker(cx);
                    } else {
                        s.open_settings(cx);
                    }
                });
            });
        if let Some(color) = dot_color {
            title_area = title_area.child(
                div()
                    .size(px(8.0))
                    .flex_none()
                    .rounded(px(4.0))
                    .bg(rgb(color)),
            );
        }
        title_area = title_area.child(
            div()
                .min_w(px(0.0))
                .flex_1()
                .truncate()
                .text_size(px(15.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(title_color))
                .child(title),
        );

        let drag_area = div()
            .id("bar-drag")
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.0))
            .h_full()
            .window_control_area(WindowControlArea::Drag)
            .child(
                div()
                    .id("sync-indicator")
                    .size(px(18.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icons::icon(sync_icon, 16.0, sync_color)),
            )
            .child(
                div()
                    .font_family(theme::FONT_MONO)
                    .text_size(px(18.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(timer_color))
                    .child(time_text),
            );

        let play_state = state_entity.clone();
        let play_button = div()
            .id("btn-play")
            .size(px(32.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(10.0))
            .bg(rgb(theme::ACCENT))
            .hover(|style| style.bg(rgb(theme::ACCENT_HOVER)))
            .cursor_pointer()
            .aria_label(if running {
                "暂停"
            } else if paused {
                "继续计时"
            } else {
                "开始计时"
            })
            .child(icons::icon(
                if running { icons::PAUSE } else { icons::PLAY },
                18.0,
                theme::ON_ACCENT,
            ))
            .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                let _ = play_state.update(cx, |s, cx| s.toggle_play(cx));
            });

        let stop_state = state_entity.clone();
        let stop_button = div()
            .id("btn-stop")
            .size(px(32.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(10.0))
            .bg(rgb(theme::SURFACE))
            .hover(|style| style.bg(rgb(theme::SURFACE_HOVER)))
            .cursor_pointer()
            .aria_label("停止本轮")
            .child(icons::icon(
                icons::STOP,
                14.0,
                if state.timer.is_idle() { theme::TEXT_DIM } else { theme::TEXT },
            ))
            .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                let _ = stop_state.update(cx, |s, cx| s.stop(cx));
            });

        div()
            .id("bar-root")
            .relative()
            .size_full()
            .flex()
            .items_center()
            .gap(px(6.0))
            .px(px(12.0))
            .bg(rgb(theme::BAR_BG))
            .font_family(theme::FONT_UI)
            .text_size(px(15.0))
            .text_color(rgb(theme::TEXT))
            .key_context("Bar")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_click))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
            }))
            .child(menu_button)
            .child(title_area)
            .child(drag_area)
            .child(play_button)
            .child(stop_button)
    }
}
