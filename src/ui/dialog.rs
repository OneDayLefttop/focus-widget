//! Modal-style dialog windows: exit confirmation, open-record conflict,
//! uncertain create/relation and messages.

use std::collections::HashMap;

use gpui::{
    AppContext, Context, Entity, FocusHandle, FontWeight, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, Render, Window, div, prelude::*, px, rgb,
};
use uuid::Uuid;

use crate::app::{
    AppState, KeepChoice, LocalActiveInfo, MessageAction, MessageDialog, OpenConflict,
    UncertainConflict, UncertainKind,
};
use crate::domain::session::local_datetime;
use crate::domain::timer::format_hms;
use crate::platform;
use crate::sync::worker::OpenRecord;
use crate::ui::icons;
use crate::ui::text_input::TextInput;
use crate::ui::theme;

const PAD: f32 = 20.0;

pub fn dialog_size(state: &AppState) -> (f32, f32) {
    if state.exit_dialog_open {
        (460.0, 340.0)
    } else if let Some(conflict) = &state.open_conflict {
        let items = conflict.local_active.is_some() as usize + conflict.records.len();
        let mut height = 220.0 + items as f32 * 72.0;
        if conflict.error.is_some() {
            height += 36.0;
        }
        if conflict.close_request_id.is_some() {
            height += 20.0;
        }
        (620.0, height)
    } else if state.uncertain.is_some() {
        (540.0, 372.0)
    } else if state.message_dialog.is_some() {
        (500.0, 252.0)
    } else {
        (480.0, 200.0)
    }
}

pub struct DialogView {
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    end_inputs: HashMap<String, Entity<TextInput>>,
    keep: Option<KeepChoice>,
    last_size: (f32, f32),
    self_hwnd: Option<isize>,
}

fn end_key_local() -> String {
    "local".to_string()
}

fn end_key_remote(session_id: Uuid) -> String {
    format!("remote:{session_id}")
}

impl DialogView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                window.focus(&this.focus_handle, cx);
            }
        })
        .detach();
        // Dialogs behave like modal confirmation sheets; closing the frame
        // must go through the explicit buttons.
        window.on_window_should_close(cx, |_window, _cx| false);

        let size = dialog_size(state.read(cx));
        let last_size = size;
        let self_hwnd = platform::hwnd_of(window);

        Self {
            state,
            focus_handle,
            end_inputs: HashMap::new(),
            keep: None,
            last_size,
            self_hwnd,
        }
    }

    fn resize_to(&mut self, size: (f32, f32), cx: &mut Context<Self>) {
        if (size.0 - self.last_size.0).abs() < 0.5 && (size.1 - self.last_size.1).abs() < 0.5 {
            return;
        }
        if let Some(hwnd) = self.self_hwnd {
            if let (Some((left, top, _, _)), Some(work)) = (
                platform::window_physical_rect(hwnd),
                platform::work_area_for_hwnd(hwnd),
            ) {
                let scale = work.scale.max(0.5);
                let x = left as f32 / scale;
                let y = top as f32 / scale;
                let (width, height) = size;
                crate::app::schedule_window_op(cx.foreground_executor(), move || {
                    platform::move_resize_window_logical(hwnd, x, y, width, height, scale);
                });
            }
        }
        self.last_size = size;
    }

    fn ensure_end_inputs(&mut self, keys: &[String], cx: &mut Context<Self>) {
        if keys.is_empty() {
            return;
        }
        let default_end = local_datetime(platform::now().wall_ms);
        for key in keys {
            if self.end_inputs.contains_key(key) {
                continue;
            }
            let input = cx.new(|cx| TextInput::new("YYYY-MM-DD HH:MM", false, cx));
            let text = default_end.clone();
            input.update(cx, |inp, cx| inp.set_content_silent(text, cx));
            self.end_inputs.insert(key.clone(), input);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key != "escape" && key != "enter" {
            return;
        }
        let state = self.state.clone();
        let _ = state.update(cx, |s, cx| {
            if s.exit_dialog_open {
                if key == "escape" || key == "enter" {
                    s.cancel_exit_dialog(cx);
                }
            } else if s.open_conflict.is_some() {
                if key == "escape" {
                    s.cancel_open_conflict(cx);
                }
            } else if s.uncertain.is_some() {
                if key == "escape" {
                    s.dismiss_uncertain(cx);
                }
            } else if s.message_dialog.is_some() {
                if key == "escape" {
                    s.dismiss_message_dialog(cx);
                }
            }
        });
    }

    fn footer_button(
        &self,
        id: &'static str,
        label: impl Into<String>,
        primary: bool,
        danger: bool,
        disabled: bool,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut AppState, &mut Context<AppState>) + 'static,
    ) -> gpui::AnyElement {
        let state = self.state.clone();
        let (bg, fg) = if disabled {
            (theme::surface(), theme::text_dim())
        } else if danger {
            (theme::danger(), theme::on_accent())
        } else if primary {
            (theme::accent(), theme::on_accent())
        } else {
            (theme::surface(), theme::text())
        };
        let mut el = div()
            .id(id)
            .h(px(36.0))
            .px(px(16.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .bg(rgb(bg))
            .text_size(px(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(fg))
            .child(label.into());
        if !disabled {
            let hover = if primary && !danger {
                theme::accent_hover()
            } else {
                theme::surface_hover()
            };
            el = el
                .cursor_pointer()
                .hover(move |style| style.bg(rgb(hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_this, _: &MouseDownEvent, _window, cx| {
                        let _ = state.update(cx, |s, cx| on_click(s, cx));
                    }),
                );
        }
        el.into_any_element()
    }
}

impl Render for DialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            exit_open,
            exit_hold,
            running,
            pending_review,
            timer_title,
            timer_elapsed,
            conflict,
            uncertain,
            message,
        ) = {
            let s = self.state.read(cx);
            (
                s.exit_dialog_open,
                s.exit_hold_enabled,
                s.timer.is_running(),
                s.timer.is_away_or_review(),
                s.timer.parent().map(|p| p.title.clone()),
                format_hms(s.timer.elapsed_ms(platform::now())),
                s.open_conflict.clone(),
                s.uncertain.clone(),
                s.message_dialog.clone(),
            )
        };
        let size = dialog_size(self.state.read(cx));
        self.resize_to(size, cx);

        let mut children: Vec<gpui::AnyElement> = Vec::new();
        if exit_open {
            children = self.render_exit(
                exit_hold,
                running,
                pending_review,
                timer_title,
                timer_elapsed,
                cx,
            );
        } else if let Some(conflict) = conflict {
            let keys: Vec<String> = conflict_keys(&conflict);
            self.ensure_end_inputs(&keys, cx);
            children = self.render_conflict(&conflict, cx);
        } else if let Some(uncertain) = uncertain {
            children = self.render_uncertain(&uncertain, cx);
        } else if let Some(message) = message {
            children = self.render_message(&message, cx);
        }

        div()
            .id("dialog-root")
            .size_full()
            .flex()
            .flex_col()
            .p(px(PAD))
            .bg(rgb(theme::bar_bg()))
            .font_family(theme::FONT_UI)
            .text_size(px(13.0))
            .text_color(rgb(theme::text()))
            .key_context("Dialog")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .children(children)
    }
}

fn conflict_keys(conflict: &OpenConflict) -> Vec<String> {
    let mut keys = Vec::new();
    if conflict.local_active.is_some() {
        keys.push(end_key_local());
    }
    for rec in &conflict.records {
        keys.push(end_key_remote(rec.session_id));
    }
    keys
}

impl DialogView {
    fn render_exit(
        &self,
        exit_hold: bool,
        running: bool,
        pending_review: bool,
        timer_title: Option<String>,
        timer_elapsed: String,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let mut children: Vec<gpui::AnyElement> = Vec::new();
        children.push(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::text()))
                .child("退出 Focus Widget")
                .into_any_element(),
        );
        if pending_review {
            children.push(
                div()
                    .mt(px(10.0))
                    .text_size(px(13.0))
                    .line_height(px(19.0))
                    .text_color(rgb(theme::text_muted()))
                    .child("还有一段离开时间等待确认。可以保存待确认记录并退出，重启后继续处理。")
                    .into_any_element(),
            );
            children.push(
                div()
                    .mt(px(8.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(rgb(theme::input_bg()))
                    .text_size(px(12.0))
                    .text_color(rgb(theme::text()))
                    .child(format!(
                        "{} · 已计时 {}",
                        timer_title.unwrap_or_else(|| "当前任务".into()),
                        timer_elapsed
                    ))
                    .into_any_element(),
            );
            children.push(div().flex_1().into_any_element());
            let save_btn = self.footer_button(
                "exit-save-pending",
                "保存待确认记录并退出",
                false,
                true,
                false,
                cx,
                |s, cx| s.exit_save_pending_and_quit(cx),
            );
            let cancel_btn = self.footer_button(
                "exit-cancel",
                "取消",
                true,
                false,
                false,
                cx,
                |s, cx| s.cancel_exit_dialog(cx),
            );
            children.push(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(save_btn)
                    .child(cancel_btn)
                    .into_any_element(),
            );
            return children;
        }
        children.push(
            div()
                .mt(px(10.0))
                .text_size(px(13.0))
                .line_height(px(19.0))
                .text_color(rgb(theme::text_muted()))
                .child("本轮计时仍在进行中。退出前请选择如何处理这一轮计时。")
                .into_any_element(),
        );
        if running {
            children.push(
                div()
                    .mt(px(8.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(rgb(theme::input_bg()))
                    .text_size(px(12.0))
                    .text_color(rgb(theme::text()))
                    .child(format!(
                        "{} · 已计时 {}",
                        timer_title.unwrap_or_else(|| "当前任务".into()),
                        timer_elapsed
                    ))
                    .into_any_element(),
            );
        }
        children.push(div().flex_1().into_any_element());
        let stop_btn = self.footer_button(
            "exit-stop",
            "停止并退出",
            false,
            true,
            false,
            cx,
            |s, cx| s.exit_stop_and_quit(cx),
        );
        let keep_btn = self.footer_button(
            "exit-keep",
            "保持计时并退出",
            false,
            false,
            !exit_hold,
            cx,
            |s, cx| s.exit_keep_timing_and_quit(cx),
        );
        let cancel_btn = self.footer_button(
            "exit-cancel",
            "取消",
            true,
            false,
            false,
            cx,
            |s, cx| s.cancel_exit_dialog(cx),
        );
        children.push(
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(stop_btn)
                .child(keep_btn)
                .child(cancel_btn)
                .into_any_element(),
        );
        if !exit_hold {
            children.push(
                div()
                    .mt(px(8.0))
                    .text_size(px(11.0))
                    .text_color(rgb(theme::text_dim()))
                    .child("保持计时退出要求远程记录已建立（子任务与关联均已同步）。")
                    .into_any_element(),
            );
        } else {
            children.push(
                div()
                    .mt(px(8.0))
                    .text_size(px(11.0))
                    .line_height(px(16.0))
                    .text_color(rgb(theme::text_dim()))
                    .child("保持计时并退出后，重新打开应用会从起点补算经过时间；退出期间无法检测空闲，离开时间不会被记录。")
                    .into_any_element(),
            );
        }
        children
    }

    fn render_conflict(
        &mut self,
        conflict: &OpenConflict,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let mut children: Vec<gpui::AnyElement> = Vec::new();
        let has_local = conflict.local_active.is_some();
        let local_no_child = conflict
            .local_active
            .as_ref()
            .map(|l| l.child_task_id.is_none())
            .unwrap_or(false);
        let default_keep = if has_local {
            KeepChoice::Local
        } else {
            conflict
                .records
                .first()
                .map(|r| KeepChoice::Remote(r.session_id))
                .unwrap_or(KeepChoice::Local)
        };
        let keep = self.keep.clone().unwrap_or_else(|| default_keep.clone());
        // If the previously chosen remote record vanished, fall back.
        let keep = match &keep {
            KeepChoice::Remote(id)
                if !conflict.records.iter().any(|r| r.session_id == *id) =>
            {
                default_keep.clone()
            }
            _ => keep,
        };
        self.keep = Some(keep.clone());

        children.push(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::text()))
                .child("发现未结束的计时记录")
                .into_any_element(),
        );
        children.push(
            div()
                .mt(px(6.0))
                .text_size(px(12.0))
                .line_height(px(18.0))
                .text_color(rgb(theme::text_muted()))
                .child(
                    "请选择一条记录保留，并为其他记录确认结束时间。未结束记录可能来自其他设备或上次同步中断。",
                )
                .into_any_element(),
        );

        let mut row_index = 0usize;
        if let Some(local) = &conflict.local_active {
            let kept = matches!(keep, KeepChoice::Local);
            let title = local.parent_title.clone();
            let meta = format!(
                "本机正在计时 · 开始 {} · {}",
                local_datetime(local.started_at_ms),
                match local.child_task_id {
                    Some(id) => format!("子任务 #{id}"),
                    None => "尚未创建子任务".to_string(),
                }
            );
            let key = end_key_local();
            children.push(self.conflict_row(
                row_index,
                "local",
                title,
                meta,
                kept,
                &key,
                KeepChoice::Local,
                conflict,
                cx,
            ));
            row_index += 1;
        }
        for rec in &conflict.records {
            let kept = matches!(keep, KeepChoice::Remote(id) if id == rec.session_id);
            let key = end_key_remote(rec.session_id);
            let title = if rec.title.trim().is_empty() {
                format!("子任务 #{}", rec.child_task_id)
            } else {
                rec.title.clone()
            };
            let meta = format!(
                "Vikunja 未结束记录 · 任务 #{} · 父任务 #{} · 开始 {}",
                rec.child_task_id,
                rec.parent_id,
                local_datetime(rec.started_at_ms)
            );
            children.push(self.conflict_row(
                row_index,
                "remote",
                title,
                meta,
                kept,
                &key,
                KeepChoice::Remote(rec.session_id),
                conflict,
                cx,
            ));
            row_index += 1;
        }
        if local_no_child && has_local {
            children.push(
                div()
                    .mt(px(6.0))
                    .text_size(px(11.0))
                    .text_color(rgb(theme::warn()))
                    .child("本机当前记录尚未在 Vikunja 中建立子任务，不能选择结束它；请保留本机记录。")
                    .into_any_element(),
            );
        }
        if conflict.close_request_id.is_some() {
            children.push(
                div()
                    .mt(px(6.0))
                    .text_size(px(12.0))
                    .text_color(rgb(theme::text_muted()))
                    .child("正在结束其他记录…")
                    .into_any_element(),
            );
        }
        if let Some(error) = &conflict.error {
            children.push(
                div()
                    .mt(px(6.0))
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(rgb(theme::danger()))
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        children.push(div().flex_1().into_any_element());

        let busy = conflict.close_request_id.is_some();
        let cancel_btn = self.footer_button(
            "conflict-cancel",
            "取消",
            false,
            false,
            busy,
            cx,
            |s, cx| s.cancel_open_conflict(cx),
        );
        let state = self.state.clone();
        let inputs: HashMap<String, String> = self
            .end_inputs
            .iter()
            .map(|(key, input)| (key.clone(), input.read(cx).content().to_string()))
            .collect();
        let confirm_state = self.state.clone();
        let confirm_keep = keep.clone();
        let confirm = div()
            .id("conflict-confirm")
            .h(px(36.0))
            .px(px(16.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .bg(rgb(if busy { theme::surface() } else { theme::accent() }))
            .text_size(px(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(if busy { theme::text_dim() } else { theme::on_accent() }))
            .child(if busy { "正在提交…" } else { "确认并结束其他记录" });
        let confirm = if busy {
            confirm
        } else {
            confirm
                .cursor_pointer()
                .hover(|style| style.bg(rgb(theme::accent_hover())))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_this, _: &MouseDownEvent, _window, cx| {
                        let _ = confirm_state.update(cx, |s, cx| {
                            s.resolve_open_conflict(confirm_keep.clone(), &inputs, cx)
                        });
                    }),
                )
        };
        let _ = state;
        children.push(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(10.0))
                .child(cancel_btn)
                .child(confirm)
                .into_any_element(),
        );
        children
    }

    #[allow(clippy::too_many_arguments)]
    fn conflict_row(
        &mut self,
        row_index: usize,
        _kind: &'static str,
        title: String,
        meta: String,
        kept: bool,
        key: &str,
        choice: KeepChoice,
        conflict: &OpenConflict,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let mut row = div()
            .id(("conflict-row", row_index))
            .flex()
            .items_center()
            .gap(px(10.0))
            .min_h(px(62.0))
            .px(px(10.0))
            .py(px(6.0))
            .mb(px(8.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(rgb(if kept { theme::accent() } else { theme::border() }))
            .bg(rgb(if kept {
                theme::selected_row()
            } else {
                theme::input_bg()
            }));
        row = row.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .truncate()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(theme::text()))
                        .child(title),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(rgb(theme::text_muted()))
                        .child(meta),
                ),
        );

        let busy = conflict.close_request_id.is_some();
        let choice_for_click = choice.clone();
        let keep_btn = div()
            .id(("keep-btn", row_index))
            .flex_none()
            .h(px(28.0))
            .px(px(9.0))
            .flex()
            .items_center()
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(if kept { theme::accent() } else { theme::border() }))
            .bg(rgb(if kept {
                theme::accent()
            } else {
                theme::surface()
            }))
            .text_size(px(12.0))
            .text_color(rgb(if kept {
                theme::on_accent()
            } else {
                theme::text()
            }))
            .child(if kept { "保留中" } else { "保留此项" });
        let keep_btn = if busy {
            keep_btn
        } else {
            keep_btn
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        this.keep = Some(choice_for_click.clone());
                        cx.notify();
                    }),
                )
        };
        row = row.child(keep_btn);

        if !kept {
            let mut end_col = div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(theme::text_muted()))
                        .child("结束时间"),
                );
            if let Some(input) = self.end_inputs.get(key).cloned() {
                end_col = end_col.child(
                    div()
                        .w(px(160.0))
                        .h(px(30.0))
                        .px(px(8.0))
                        .flex()
                        .items_center()
                        .rounded(px(6.0))
                        .bg(rgb(theme::input_bg()))
                        .border_1()
                        .border_color(rgb(theme::border()))
                        .text_size(px(12.0))
                        .text_color(rgb(theme::text()))
                        .child(input),
                );
            }
            row = row.child(end_col);
        } else {
            row = row.child(
                div()
                    .flex_none()
                    .text_size(px(11.0))
                    .text_color(rgb(theme::accent()))
                    .child("保留后不结束此记录"),
            );
        }
        row.into_any_element()
    }

    fn render_uncertain(
        &self,
        uncertain: &UncertainConflict,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let mut children: Vec<gpui::AnyElement> = Vec::new();
        let string_id = format!("会话 {}", short_uuid(uncertain_id(&uncertain.kind)));
        let (title, body) = match uncertain.kind {
            UncertainKind::Create(_) => (
                "无法确认子任务是否已创建",
                "创建工时子任务的请求超时，服务器可能已经创建了记录。为防止重复创建，应用不会自动重发。",
            ),
            UncertainKind::Relation(_) => (
                "无法确认任务关联是否已建立",
                "创建父子任务关系的请求超时，服务器可能已经建立了该关系。为防止重复关联，应用不会自动重发。",
            ),
        };
        children.push(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::text()))
                .child(title)
                .into_any_element(),
        );
        children.push(
            div()
                .mt(px(6.0))
                .text_size(px(11.0))
                .text_color(rgb(theme::text_dim()))
                .child(string_id)
                .into_any_element(),
        );
        children.push(
            div()
                .mt(px(10.0))
                .text_size(px(13.0))
                .line_height(px(19.0))
                .text_color(rgb(theme::text_muted()))
                .child(body)
                .into_any_element(),
        );
        if let Some(error) = &uncertain.error {
            children.push(
                div()
                    .mt(px(10.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(rgb(theme::input_bg()))
                    .border_1()
                    .border_color(rgb(theme::border()))
                    .text_size(px(12.0))
                    .line_height(px(17.0))
                    .text_color(rgb(theme::warn()))
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        let hint = if uncertain.busy {
            "正在检查服务器上的记录…"
        } else {
            match uncertain.kind {
                UncertainKind::Create(_) => {
                    if uncertain.checked_not_found {
                        "已确认服务器上没有对应的子任务，可以安全地重新创建。"
                    } else {
                        "请先按会话 UUID 重新检查服务器；确认不存在后才能重新创建。"
                    }
                }
                UncertainKind::Relation(_) => {
                    "请确认服务器上尚未建立该关系，然后再重试创建关联。"
                }
            }
        };
        children.push(
            div()
                .mt(px(10.0))
                .text_size(px(12.0))
                .line_height(px(17.0))
                .text_color(rgb(theme::text_dim()))
                .child(hint)
                .into_any_element(),
        );
        children.push(div().flex_1().into_any_element());

        match uncertain.kind {
            UncertainKind::Create(_) => {
                let busy = uncertain.busy;
                let can_resend = uncertain.checked_not_found && !busy;
                let later = self.footer_button(
                    "uncertain-later",
                    "稍后处理",
                    false,
                    false,
                    false,
                    cx,
                    |s, cx| s.dismiss_uncertain(cx),
                );
                let recheck = self.footer_button(
                    "uncertain-recheck",
                    "按 UUID 重新检查",
                    false,
                    false,
                    busy,
                    cx,
                    |s, cx| s.recheck_create(cx),
                );
                let resend = self.footer_button(
                    "uncertain-resend",
                    "确认重新创建",
                    true,
                    false,
                    !can_resend,
                    cx,
                    |s, cx| s.confirm_resend_create(cx),
                );
                children.push(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(10.0))
                        .child(later)
                        .child(recheck)
                        .child(resend)
                        .into_any_element(),
                );
            }
            UncertainKind::Relation(_) => {
                let busy = uncertain.busy;
                let later = self.footer_button(
                    "uncertain-later",
                    "稍后处理",
                    false,
                    false,
                    false,
                    cx,
                    |s, cx| s.dismiss_uncertain(cx),
                );
                let retry = self.footer_button(
                    "uncertain-retry-relation",
                    "确认重试关联",
                    true,
                    false,
                    busy,
                    cx,
                    |s, cx| s.confirm_retry_relation(cx),
                );
                children.push(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(10.0))
                        .child(later)
                        .child(retry)
                        .into_any_element(),
                );
            }
        }
        children
    }

    fn render_message(
        &self,
        message: &MessageDialog,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let mut children: Vec<gpui::AnyElement> = Vec::new();
        children.push(
            div()
                .text_size(px(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(theme::text()))
                .child(message.title.clone())
                .into_any_element(),
        );
        children.push(
            div()
                .mt(px(10.0))
                .flex_1()
                .min_h(px(0.0))
                .text_size(px(13.0))
                .line_height(px(20.0))
                .text_color(rgb(theme::text_muted()))
                .child(message.body.clone())
                .into_any_element(),
        );
        let primary_label = message.primary_label.clone();
        let action = message.action.clone();
        let state = self.state.clone();
        let primary = div()
            .id("message-primary")
            .h(px(36.0))
            .px(px(16.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .bg(rgb(theme::accent()))
            .hover(|style| style.bg(rgb(theme::accent_hover())))
            .cursor_pointer()
            .text_size(px(13.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(theme::on_accent()))
            .child(primary_label)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_this, _: &MouseDownEvent, _window, cx| {
                    let action = action.clone();
                    let _ = state.update(cx, |s, cx| {
                        if matches!(s.message_dialog.as_ref().map(|m| &m.action), Some(a) if a == &action)
                        {
                            s.handle_message_action(cx);
                        } else {
                            s.dismiss_message_dialog(cx);
                        }
                    });
                }),
            );
        let mut footer = div().flex().items_center().justify_end().gap(px(10.0));
        if message.action != MessageAction::Close {
            let close = self.footer_button(
                "message-close",
                "关闭",
                false,
                false,
                false,
                cx,
                |s, cx| s.dismiss_message_dialog(cx),
            );
            footer = footer.child(close);
        }
        footer = footer.child(primary);
        children.push(footer.into_any_element());
        children
    }
}

fn uncertain_id(kind: &UncertainKind) -> Uuid {
    match kind {
        UncertainKind::Create(id) | UncertainKind::Relation(id) => *id,
    }
}

fn short_uuid(id: Uuid) -> String {
    let s = id.to_string();
    s.chars().take(8).collect()
}

#[allow(dead_code)]
fn _keep_icons_used() -> gpui::Svg {
    icons::icon(icons::CHECK, 12.0, theme::accent())
}

#[allow(dead_code)]
fn _keep_local_active(_: &LocalActiveInfo, _: &OpenRecord) {}
