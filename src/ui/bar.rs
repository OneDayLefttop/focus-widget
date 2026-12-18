//! The always-on-top resident timer bar.
//!
//! Two layouts share one GPUI window: Mini (410 x 56) with the task name and
//! HH:MM:SS, and Compact (148 x 40) with HH:MM only. The mode toggle only
//! changes the layout; it never dispatches timer commands.

use std::time::Duration;

use gpui::{
    Context, Entity, FocusHandle, FontWeight, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, Render, Window, WindowControlArea, div, prelude::*, px, rgb,
};

use crate::app::{AppState, BAR_HEIGHT};
use crate::domain::timer::{SyncState, format_compact, format_hms};
use crate::platform;
use crate::storage::config::WidgetMode;
use crate::ui::icons;
use crate::ui::theme;

pub struct BarView {
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    tick_running: bool,
}

fn tooltip_hover(
    state: Entity<AppState>,
    cx: &mut Context<BarView>,
    lines: Vec<(String, u32)>,
) -> impl Fn(&bool, &mut Window, &mut gpui::App) + 'static {
    cx.listener(move |_this, hovered: &bool, window: &mut Window, cx| {
        if *hovered {
            let pos = window.mouse_position();
            let x = pos.x.as_f32();
            let y = pos.y.as_f32();
            let lines = lines.clone();
            let _ = state.update(cx, |s, cx| s.schedule_bar_tooltip(lines, x, y, cx));
        } else {
            let _ = state.update(cx, |s, cx| s.hide_tooltip(cx));
        }
    })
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
                // Mini refreshes every second. Compact schedules the next whole
                // minute of the round so the display changes exactly on the
                // minute boundary.
                let delay = this
                    .update(cx, |view, cx| {
                        let state = view.state.read(cx);
                        let running = state.timer.is_running();
                        let mode = state.widget_mode;
                        if !running {
                            Duration::from_secs(1)
                        } else if mode == WidgetMode::Compact {
                            let elapsed = state.timer.elapsed_ms(platform::now());
                            // Compact switches units: seconds below 1h, minutes
                            // below 24h, hours afterwards.
                            let boundary = if elapsed < 3_600_000 {
                                1_000
                            } else if elapsed < 86_400_000 {
                                60_000
                            } else {
                                3_600_000
                            };
                            let remaining = boundary - (elapsed % boundary);
                            Duration::from_millis(remaining.clamp(100, boundary))
                        } else {
                            Duration::from_secs(1)
                        }
                    })
                    .unwrap_or(Duration::from_secs(1));
                cx.background_executor().timer(delay).await;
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
        let _ = state.update(cx, |s, cx| {
            s.hide_tooltip(cx);
            s.open_bar_menu(x, y, cx);
        });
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
            let _ = state.update(cx, |s, cx| {
                let height = s
                    .bar_bounds
                    .map(|(_, _, _, h)| h)
                    .unwrap_or(BAR_HEIGHT);
                s.open_bar_menu(16.0, height - 6.0, cx);
            });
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
        let mode = state.widget_mode;
        let running = state.timer.is_running();
        let paused = state.timer.is_paused();
        let away = state.timer.is_away();
        let review = state.timer.is_review();
        let configured = state.configured;
        let parent = state.timer.parent().cloned();
        let review_info = state.timer.review();
        let sync_state = state.sync.state;
        let sync_message = state.sync.message.clone();
        let notice = state.notice.clone();

        let elapsed = state.timer.elapsed_ms(now);
        let time_text = if mode == WidgetMode::Compact {
            format_compact(elapsed)
        } else {
            format_hms(elapsed)
        };
        let timer_color = if running {
            theme::accent()
        } else if paused || away || review {
            theme::warn()
        } else {
            theme::text_muted()
        };

        let title: String = if !configured {
            "连接 Vikunja".into()
        } else if let Some(parent) = &parent {
            parent.title.clone()
        } else {
            "选择任务".into()
        };
        let title_color = if !configured || parent.is_none() {
            if !configured { theme::text() } else { theme::text_dim() }
        } else {
            theme::text()
        };
        let dot_color = if configured {
            parent
                .as_ref()
                .and_then(|p| p.project_color.as_deref())
                .and_then(theme::parse_hex_color)
                .or(Some(theme::text_dim()))
        } else {
            None
        };
        let sync_label = match sync_state {
            SyncState::Clean => "已同步",
            SyncState::Sending => "同步中…",
            SyncState::Pending => "待重试",
            SyncState::Conflict => "冲突，需要处理",
        };
        let sync_color_text = match sync_state {
            SyncState::Clean => theme::text_muted(),
            SyncState::Sending => theme::accent(),
            SyncState::Pending => theme::warn(),
            SyncState::Conflict => theme::danger(),
        };

        let mut tooltip_lines: Vec<(String, u32)> = Vec::new();
        if let Some(parent) = &parent {
            tooltip_lines.push((format!("项目：{}", parent.full_project_path()), theme::text()));
            tooltip_lines.push((
                format!("任务：{}  {}", parent.title, parent.display_id()),
                theme::text(),
            ));
        } else if configured {
            tooltip_lines.push(("尚未选择任务 · 点击此处或按 Ctrl+K 选择".into(), theme::text_muted()));
        } else {
            tooltip_lines.push(("尚未连接 Vikunja · 点击此处打开设置".into(), theme::text_muted()));
        }
        if let Some(info) = &review_info {
            let end = info.returned_at_ms.unwrap_or(info.away_start_ms);
            let minutes = ((end.saturating_sub(info.away_start_ms)).max(0) as u64 / 60_000).max(1);
            if review {
                tooltip_lines.push((format!("待确认 · {minutes} 分钟"), theme::warn()));
            } else {
                tooltip_lines.push(("检测到空闲，计时已暂停".into(), theme::warn()));
            }
            tooltip_lines.push(("等待确认，Vikunja 尚未结算".into(), theme::text_muted()));
        }
        tooltip_lines.push((
            "本轮累计：本轮已结束片段之和 + 当前片段经过时间；暂停后再继续会新建一条子任务，累计不中断。"
                .into(),
            theme::text_muted(),
        ));
        tooltip_lines.push((format!("同步：{sync_label}"), sync_color_text));
        if let Some(message) = &sync_message {
            let short: String = message.chars().take(140).collect();
            tooltip_lines.push((format!("　{short}"), theme::text_muted()));
        }
        if let Some(note) = &notice {
            let short: String = note.chars().take(160).collect();
            tooltip_lines.push((format!("提示：{short}"), theme::warn()));
        }

        let state_entity = self.state.clone();

        // ---- Mini: hamburger ------------------------------------------------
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
            .hover(|style| style.bg(rgb(theme::surface())))
            .aria_label("菜单")
            .child(icons::icon(icons::MENU, 20.0, theme::text()))
            .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _window, cx| {
                let x = event.position.x.as_f32();
                let y = event.position.y.as_f32();
                let _ = menu_state.update(cx, |s, cx| {
                    s.hide_tooltip(cx);
                    s.open_bar_menu(x, y, cx);
                });
            });

        // ---- Mini: project dot + task name ---------------------------------
        let click_state = state_entity.clone();
        let title_hover = tooltip_hover(state_entity.clone(), cx, tooltip_lines.clone());
        let mut title_area = div()
            .id("bar-title")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .flex()
            .items_center()
            .gap(px(6.0))
            .cursor_pointer()
            .on_hover(title_hover)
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

        // ---- time / drag area ----------------------------------------------
        // Compact has no task name, so hovering the time reveals it together
        // with the full HH:MM:SS. Mini already shows both; hovering the timer
        // there must not open the task detail tooltip.
        let mut time_el = div()
            .id("bar-time")
            .font_family(theme::FONT_MONO)
            .text_size(if mode == WidgetMode::Compact { px(17.0) } else { px(18.0) })
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(timer_color))
            .child(time_text);
        if mode == WidgetMode::Compact {
            let full = parent.as_ref().map(|p| p.title.clone()).unwrap_or_default();
            let time_tip = vec![
                (full, theme::text()),
                (format!("本轮累计：{}", format_hms(elapsed)), theme::text_muted()),
            ];
            time_el = time_el.on_hover(tooltip_hover(state_entity.clone(), cx, time_tip));
        }
        let drag_state = state_entity.clone();
        let mut drag_area = div()
            .id("bar-drag")
            .flex()
            .items_center()
            .h_full()
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down(
                MouseButton::Left,
                move |_, _window, cx| {
                    let _ = drag_state.update(cx, |s, cx| {
                        if s.picker_open {
                            s.close_picker(cx);
                        }
                        if s.timer.is_review() {
                            s.show_review_card(false, cx);
                        }
                    });
                },
            )
            .child(time_el);
        if mode == WidgetMode::Compact {
            drag_area = drag_area.flex_1().min_w(px(0.0)).pl(px(4.0));
        } else {
            drag_area = drag_area.flex_none();
        }

        // ---- main action button --------------------------------------------
        let main_state = state_entity.clone();
        let main_button = if away || review {
            let clock_text = if review {
                "待确认 · 点击处理"
            } else {
                "检测到空闲，计时已暂停"
            };
            div()
                .id("btn-clock")
                .size(px(32.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.0))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(theme::surface())))
                .aria_label("处理空闲时间")
                .on_hover(tooltip_hover(
                    state_entity.clone(),
                    cx,
                    vec![(clock_text.to_string(), theme::warn())],
                ))
                .child(icons::icon(icons::CLOCK, 20.0, theme::warn()))
                .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                    let _ = main_state.update(cx, |s, cx| {
                        if s.picker_open {
                            s.close_picker(cx);
                        }
                        s.show_review_card(false, cx);
                    });
                })
        } else {
            div()
                .id("btn-play")
                .size(px(32.0))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.0))
                .cursor_pointer()
                .hover(|style| style.bg(rgb(theme::surface())))
                .aria_label(if running {
                    "暂停"
                } else if paused {
                    "继续计时"
                } else {
                    "开始计时"
                })
                .child(icons::icon(
                    if running { icons::PAUSE } else { icons::PLAY },
                    20.0,
                    if running {
                        theme::accent()
                    } else if paused {
                        theme::warn()
                    } else {
                        theme::text()
                    },
                ))
                .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                    let _ = main_state.update(cx, |s, cx| s.toggle_play(cx));
                })
        };

        // ---- mode toggle ----------------------------------------------------
        let mode_state = state_entity.clone();
        let mode_label = if mode == WidgetMode::Mini {
            "切换到极简模式"
        } else {
            "展开标准模式"
        };
        let mode_button = div()
            .id("btn-mode")
            .size(px(32.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::surface())))
            .aria_label(mode_label)
            .on_hover(tooltip_hover(
                state_entity.clone(),
                cx,
                vec![(mode_label.to_string(), theme::text())],
            ))
            .child(icons::icon(
                if mode == WidgetMode::Mini {
                    icons::MINIMIZE_2
                } else {
                    icons::MAXIMIZE_2
                },
                18.0,
                theme::text(),
            ))
            .on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                let _ = mode_state.update(cx, |s, cx| s.toggle_widget_mode(cx));
            });

        let mut root = div()
            .id("bar-root")
            .relative()
            .size_full()
            .flex()
            .items_center()
            .gap(px(6.0))
            .px(px(if mode == WidgetMode::Compact { 8.0 } else { 12.0 }))
            .bg(rgb(theme::bar_bg()))
            .font_family(theme::FONT_UI)
            .text_size(px(15.0))
            .text_color(rgb(theme::text()))
            .key_context("Bar")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::on_right_click))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
                let state = this.state.clone();
                let _ = state.update(cx, |s, cx| s.hide_tooltip(cx));
            }));
        if mode == WidgetMode::Mini {
            root = root.child(menu_button).child(title_area);
        }
        root.child(drag_area).child(main_button).child(mode_button)
    }
}
