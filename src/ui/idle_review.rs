//! Idle review card: a separate non-modal floating window.
//!
//! It appears once after the user returns, never steals focus on automatic
//! appearance, and collapses (without deciding) on Esc, close, click outside
//! or "稍后处理". The decision is applied through `AppState::resolve_review`.

use gpui::{
    AppContext, Context, Entity, FocusHandle, FontWeight, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, Render, Window, div, prelude::*, px, rgb,
};

use crate::app::AppState;
use crate::domain::absence::{format_local_range, interval_ms};
use crate::domain::session::{local_hhmm, parse_local_end_time};
use crate::domain::timer::ReviewDecision;
use crate::platform;
use crate::ui::icons;
use crate::ui::text_input::TextInput;
use crate::ui::theme;

const PAD: f32 = 20.0;

pub struct ReviewView {
    state: Entity<AppState>,
    focus_handle: FocusHandle,
    include_focus: FocusHandle,
    rest_focus: FocusHandle,
    continue_focus: FocusHandle,
    later_focus: FocusHandle,
    close_focus: FocusHandle,
    manual_focus: FocusHandle,
    manual_input: Option<Entity<TextInput>>,
    error: Option<String>,
    seen_active: bool,
}

impl ReviewView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.seen_active = true;
            } else if this.seen_active {
                let state = this.state.clone();
                let _ = state.update(cx, |s, cx| s.close_review_card(cx));
            }
        })
        .detach();
        window.on_window_should_close(cx, |_window, _cx| true);

        let manual_review = state.read(cx).manual_review;
        let manual_input = if manual_review {
            let input = cx.new(|cx| TextInput::new("HH:MM", false, cx));
            let away_start = state.read(cx).timer.review().map(|r| r.away_start_ms);
            if let Some(start) = away_start {
                input.update(cx, |inp, cx| {
                    inp.set_content_silent(local_hhmm(start), cx);
                });
            }
            Some(input)
        } else {
            None
        };
        if let Some(input) = &manual_input {
            let handle = input.read(cx).focus_handle();
            window.focus(&handle, cx);
        }

        Self {
            state,
            focus_handle,
            include_focus: cx.focus_handle(),
            rest_focus: cx.focus_handle(),
            continue_focus: cx.focus_handle(),
            later_focus: cx.focus_handle(),
            close_focus: cx.focus_handle(),
            manual_focus: cx.focus_handle(),
            manual_input,
            error: None,
            seen_active: window.is_window_active(),
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let _ = state.update(cx, |s, cx| s.close_review_card(cx));
    }

    fn resolve(&mut self, decision: ReviewDecision, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let _ = state.update(cx, |s, cx| s.resolve_review(decision, cx));
    }

    fn confirm_manual(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.manual_input.clone() else {
            return;
        };
        let text = input.read(cx).content().to_string();
        let state = self.state.clone();
        let result: Result<(), String> = state.update(cx, |s, cx| -> Result<(), String> {
            let now = platform::now();
            let Some(info) = s.timer.review() else {
                return Err("没有待确认的离开记录。".to_string());
            };
            let end = parse_local_end_time(&text, now.wall_ms)
                .ok_or_else(|| "结束时间格式应为 HH:MM。".to_string())?;
            if end < info.away_start_ms {
                return Err("结束时间不能早于离开时间。".to_string());
            }
            if end > now.wall_ms + 60_000 {
                return Err("结束时间不能晚于当前时间。".to_string());
            }
            s.confirm_manual_review(end, cx);
            Ok(())
        });
        if let Err(err) = result {
            self.error = Some(err);
            cx.notify();
        }
    }

    fn cycle_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let manual = self.state.read(cx).manual_review;
        let pending = self.state.read(cx).pending_intent.is_some();
        let mut handles: Vec<FocusHandle> = vec![self.include_focus.clone(), self.rest_focus.clone()];
        if manual {
            handles.push(self.manual_focus.clone());
        }
        if !pending {
            handles.push(self.continue_focus.clone());
        }
        handles.push(self.later_focus.clone());
        handles.push(self.close_focus.clone());
        let current = handles
            .iter()
            .position(|h| h.is_focused(window))
            .unwrap_or(handles.len().saturating_sub(1));
        let next = (current + 1) % handles.len();
        window.focus(&handles[next], cx);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => self.close(cx),
            "tab" => self.cycle_focus(window, cx),
            "enter" => {
                let manual = self.state.read(cx).manual_review;
                if self.include_focus.is_focused(window) && !manual {
                    self.resolve(ReviewDecision::Include, cx);
                } else if self.rest_focus.is_focused(window) && !manual {
                    self.resolve(ReviewDecision::Rest, cx);
                } else if self.manual_focus.is_focused(window) {
                    self.confirm_manual(cx);
                } else if self.later_focus.is_focused(window) || self.close_focus.is_focused(window) {
                    self.close(cx);
                } else if self.continue_focus.is_focused(window) {
                    let state = self.state.clone();
                    let _ = state.update(cx, |s, cx| {
                        s.review_continue_after = !s.review_continue_after;
                        cx.notify();
                    });
                }
            }
            _ => {}
        }
    }
}

impl Render for ReviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (review, parent_title, pending_intent, continue_after, manual) = {
            let s = self.state.read(cx);
            (
                s.timer.review(),
                s.timer.parent().map(|p| p.title.clone()).unwrap_or_default(),
                s.pending_intent.clone(),
                s.review_continue_after,
                s.manual_review,
            )
        };
        let Some(info) = review else {
            return div()
                .size_full()
                .bg(rgb(theme::bar_bg()))
                .into_any_element();
        };
        let returned = info.returned_at_ms.unwrap_or(info.away_start_ms);
        let interval = interval_ms(info.away_start_ms, returned);
        let include_total = info.round_prior_ms + info.frozen_ms + interval;
        let rest_total = info.round_prior_ms + info.frozen_ms;

        let header_icon = div()
            .size(px(36.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(10.0))
            .bg(rgb(theme::warn_surface()))
            .child(icons::icon(icons::CLOCK, 22.0, theme::warn()));

        let close_button = div()
            .id("review-close")
            .size(px(28.0))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::surface())))
            .track_focus(&self.close_focus)
            .aria_label("关闭确认卡")
            .child(icons::icon(icons::CLOSE, 16.0, theme::text_muted()))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, window, cx| {
                window.focus(&this.close_focus, cx);
                this.close(cx);
            }));

        let header = div()
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(header_icon)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::text()))
                            .child(format!(
                                "这 {} 分钟要计入任务吗？",
                                (interval / 60_000).max(1)
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(rgb(theme::text_muted()))
                            .child(format!(
                                "{parent_title} · {}",
                                format_local_range(info.away_start_ms, returned)
                            )),
                    ),
            )
            .child(close_button);

        let note = div()
            .text_size(px(13.0))
            .line_height(px(19.0))
            .text_color(rgb(theme::text_muted()))
            .child("计时已暂停。返回后等待确认的时间不计入工时。");

        let mut children: Vec<gpui::AnyElement> = Vec::new();
        children.push(header.into_any_element());
        children.push(div().mt(px(10.0)).child(note).into_any_element());

        if let Some(intent) = &pending_intent {
            children.push(
                div()
                    .mt(px(10.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(rgb(theme::input_bg()))
                    .border_1()
                    .border_color(rgb(theme::warn()))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme::warn()))
                            .child("请先处理这段时间"),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(theme::text_muted()))
                            .child(intent.label()),
                    )
                    .into_any_element(),
            );
        }

        if manual {
            let input = self.manual_input.clone();
            let mut row = div()
                .mt(px(10.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.0))
                        .text_color(rgb(theme::text_muted()))
                        .child("核对结束时间"),
                );
            if let Some(input) = input {
                row = row.child(
                    div()
                        .w(px(110.0))
                        .h(px(32.0))
                        .px(px(8.0))
                        .flex()
                        .items_center()
                        .rounded(px(7.0))
                        .bg(rgb(theme::input_bg()))
                        .border_1()
                        .border_color(rgb(theme::border()))
                        .child(input),
                );
            }
            row = row.child(
                div()
                    .id("review-manual-confirm")
                    .h(px(32.0))
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.0))
                    .bg(rgb(theme::surface()))
                    .hover(|style| style.bg(rgb(theme::surface_hover())))
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(rgb(theme::text()))
                    .track_focus(&self.manual_focus)
                    .child("确认时间范围")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| {
                            window.focus(&this.manual_focus, cx);
                            this.confirm_manual(cx);
                        }),
                    ),
            );
            children.push(row.into_any_element());
            if let Some(error) = &self.error {
                children.push(
                    div()
                        .mt(px(4.0))
                        .text_size(px(11.0))
                        .text_color(rgb(theme::danger()))
                        .child(error.clone())
                        .into_any_element(),
                );
            }
        }

        let include_button = self.action_button(
            "review-include",
            true,
            manual,
            self.include_focus.clone(),
            icons::CHECK,
            "计入任务",
            ReviewDecision::Include,
            cx,
        );
        let rest_button = self.action_button(
            "review-rest",
            false,
            manual,
            self.rest_focus.clone(),
            icons::COFFEE,
            "记为休息",
            ReviewDecision::Rest,
            cx,
        );

        children.push(
            div()
                .mt(px(14.0))
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(div().flex_1().min_w(px(0.0)).child(include_button))
                .child(div().flex_1().min_w(px(0.0)).child(rest_button))
                .into_any_element(),
        );

        children.push(
            div()
                .mt(px(8.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(theme::text_dim()))
                        .child(format!(
                            "计入任务：本轮累计将变为 {} 分钟",
                            (include_total / 60_000).max(1)
                        )),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(theme::text_dim()))
                        .child(format!(
                            "记为休息：保留 {} 分钟，不向 Vikunja 写入休息记录",
                            (rest_total / 60_000).max(1)
                        )),
                )
                .into_any_element(),
        );

        children.push(
            div()
                .mt(px(12.0))
                .h(px(1.0))
                .w_full()
                .bg(rgb(theme::border()))
                .into_any_element(),
        );

        let checkbox = div()
            .id("review-continue")
            .flex()
            .items_center()
            .gap(px(8.0))
            .cursor_pointer()
            .track_focus(&self.continue_focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.continue_focus, cx);
                    let state = this.state.clone();
                    let _ = state.update(cx, |s, cx| {
                        s.review_continue_after = !s.review_continue_after;
                        cx.notify();
                    });
                }),
            )
            .child(
                div()
                    .size(px(16.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb(if continue_after {
                        theme::accent()
                    } else {
                        theme::border()
                    }))
                    .bg(rgb(if continue_after {
                        theme::accent()
                    } else {
                        theme::input_bg()
                    }))
                    .children(continue_after.then(|| {
                        icons::icon(icons::CHECK, 12.0, theme::on_accent())
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(rgb(theme::text()))
                            .child("处理后继续计时"),
                    )
                    .children(continue_after.then(|| {
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(theme::text_dim()))
                            .child("从点击时开始新片段")
                    })),
            );

        let later = div()
            .id("review-later")
            .px(px(6.0))
            .py(px(4.0))
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(theme::surface())))
            .text_size(px(13.0))
            .text_color(rgb(theme::accent()))
            .track_focus(&self.later_focus)
            .child("稍后处理")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.later_focus, cx);
                    this.close(cx);
                }),
            );

        children.push(
            div()
                .mt(px(10.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(if pending_intent.is_some() {
                    div().into_any_element()
                } else {
                    checkbox.into_any_element()
                })
                .child(later)
                .into_any_element(),
        );

        div()
            .id("review-root")
            .size_full()
            .flex()
            .flex_col()
            .p(px(PAD))
            .bg(rgb(theme::bar_bg()))
            .font_family(theme::FONT_UI)
            .text_size(px(13.0))
            .text_color(rgb(theme::text()))
            .key_context("Review")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
            }))
            .children(children)
            .into_any_element()
    }
}

impl ReviewView {
    fn action_button(
        &self,
        id: &'static str,
        primary: bool,
        disabled: bool,
        focus: FocusHandle,
        icon: &'static [u8],
        label: &'static str,
        decision: ReviewDecision,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let bg = if disabled {
            theme::surface()
        } else if primary {
            theme::accent()
        } else {
            theme::surface()
        };
        let fg = if disabled {
            theme::text_dim()
        } else if primary {
            theme::on_accent()
        } else {
            theme::text()
        };
        div()
            .id(id)
            .w_full()
            .h(px(40.0))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .rounded(px(8.0))
            .bg(rgb(bg))
            .text_size(px(14.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(fg))
            .track_focus(&focus)
            .cursor_pointer()
            .hover(move |style| {
                if !disabled {
                    style.bg(rgb(if primary {
                        theme::accent_hover()
                    } else {
                        theme::surface_hover()
                    }))
                } else {
                    style
                }
            })
            .child(icons::icon(icon, 18.0, fg))
            .child(label)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    window.focus(&focus, cx);
                    if !disabled {
                        this.resolve(decision, cx);
                    }
                }),
            )
            .into_any_element()
    }
}
