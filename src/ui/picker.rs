//! Task picker popup: search, browse, keyboard navigation and IME-safe selection.

use std::time::Duration;

use gpui::{
    AppContext, Context, Entity, FocusHandle, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, Render, Window, div, prelude::*, px, rgb,
};

use crate::api::tasks::Task;
use crate::app::{AppState, PICKER_WIDTH};
use crate::domain::session::is_focus_task_description;
use crate::domain::timer::format_hms;
use crate::platform;
use crate::ui::icons;
use crate::ui::text_input::{TextInput, TextInputEvent};
use crate::ui::theme;

// All layout heights are multiples of 4 logical pixels so the popup height
// stays on whole physical pixels at common Windows DPI scales.
const PAD_TOP: f32 = 12.0;
const PAD_BOTTOM: f32 = 8.0;
const SEARCH_H: f32 = 40.0;
const SEARCH_MB: f32 = 4.0;
const LABEL_H: f32 = 24.0;
const ROW_H: f32 = 40.0;
const EMPTY_H: f32 = 56.0;
const FOOTER_H: f32 = 24.0;
const MAX_ROWS: usize = 8;

#[derive(Clone, Debug)]
pub struct PickerRow {
    pub task_id: i64,
    pub title: String,
    pub meta: String,
    pub color: Option<u32>,
    pub is_current: bool,
    pub hint_switch: bool,
    pub right_color: Option<u32>,
}

#[derive(Clone, Debug)]
pub struct PickerSection {
    pub label: String,
    pub rows: Vec<PickerRow>,
}

#[derive(Clone, Debug)]
pub struct PickerModel {
    pub sections: Vec<PickerSection>,
    pub flat: Vec<PickerRow>,
    pub height: f32,
    pub empty_text: Option<String>,
    pub footer_loading: bool,
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

pub fn build_model(state: &AppState, query: &str) -> PickerModel {
    let now = platform::now();
    let running = state.timer.is_running();
    let paused = state.timer.is_paused();
    let elapsed_text = format_hms(state.timer.elapsed_ms(now));
    let scope = state
        .active_instance()
        .map(|i| i.scope.clone())
        .unwrap_or_default();
    let current_id = state.timer.selected_id();
    let catalog = &state.catalog;

    let is_hidden_subtask = |task: &Task| {
        is_focus_task_description(&task.description) || task.title.starts_with("[Focus]")
    };
    let candidate_ok = |task: &Task| !task.done && !is_hidden_subtask(task) && scope.allows(task.project_id);

    let meta_for = |task: &Task| -> (String, Option<u32>) {
        let (leaf, path) = catalog.project_path(task.project_id);
        let project_label = if path.trim().is_empty() { leaf } else { path };
        let id_text = task
            .identifier
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("#{}", task.id));
        let color = catalog
            .project_color(task.project_id)
            .as_deref()
            .and_then(theme::parse_hex_color);
        (format!("{project_label}  {id_text}"), color)
    };

    let make_row = |task: &Task, is_current: bool, show_elapsed: bool| -> PickerRow {
        let (meta, color) = meta_for(task);
        let hint_switch = running && !is_current;
        let (final_meta, right_color) = if show_elapsed && (running || paused) {
            (
                elapsed_text.clone(),
                Some(if running { theme::accent() } else { theme::warn() }),
            )
        } else {
            (meta, None)
        };
        PickerRow {
            task_id: task.id,
            title: task.title.clone(),
            meta: final_meta,
            color,
            is_current,
            hint_switch,
            right_color,
        }
    };

    let mut sections: Vec<PickerSection> = Vec::new();
    let mut flat: Vec<PickerRow> = Vec::new();
    let q = query.trim();
    let show_time = q.is_empty();

    if q.is_empty() {
        // Current task first.
        if let Some(current_id) = current_id {
            if let Some(parent) = state.timer.parent() {
                let row = match catalog.task(current_id) {
                    Some(task) => make_row(task, true, show_time),
                    None => {
                        let id_text = parent.display_id();
                        let (leaf, path) = if parent.project_path.trim().is_empty() {
                            (parent.project_title.clone(), parent.project_title.clone())
                        } else {
                            (parent.project_title.clone(), parent.project_path.clone())
                        };
                        let color = parent
                            .project_color
                            .as_deref()
                            .and_then(theme::parse_hex_color);
                        let meta = if show_time && (running || paused) {
                            elapsed_text.clone()
                        } else {
                            format!("{path}  {id_text}")
                        };
                        let right_color = if show_time && (running || paused) {
                            Some(if running { theme::accent() } else { theme::warn() })
                        } else {
                            None
                        };
                        let _ = leaf;
                        PickerRow {
                            task_id: current_id,
                            title: parent.title.clone(),
                            meta,
                            color,
                            is_current: true,
                            hint_switch: false,
                            right_color,
                        }
                    }
                };
                flat.push(row.clone());
                sections.push(PickerSection {
                    label: "当前任务".into(),
                    rows: vec![row],
                });
            }
        }

        // Recent tasks.
        let recent_ids: Vec<i64> = state
            .active_instance()
            .map(|i| i.recent.clone())
            .unwrap_or_default();
        let mut recent_rows: Vec<PickerRow> = Vec::new();
        for id in recent_ids {
            if flat.len() >= MAX_ROWS {
                break;
            }
            if Some(id) == current_id {
                continue;
            }
            if flat.iter().any(|r| r.task_id == id) {
                continue;
            }
            let Some(task) = catalog.task(id) else { continue };
            if !candidate_ok(task) {
                continue;
            }
            let row = make_row(task, false, false);
            flat.push(row.clone());
            recent_rows.push(row);
        }
        let recent_empty = recent_rows.is_empty();
        if !recent_empty {
            sections.push(PickerSection {
                label: "最近使用".into(),
                rows: recent_rows,
            });
        }

        // First-run / empty recent list: offer accessible tasks for browsing.
        if sections.is_empty() || (recent_empty && flat.is_empty()) {
            let mut browse: Vec<PickerRow> = Vec::new();
            for task in catalog.tasks.iter().filter(|t| candidate_ok(t)) {
                if flat.len() >= MAX_ROWS {
                    break;
                }
                if Some(task.id) == current_id {
                    continue;
                }
                let row = make_row(task, false, false);
                flat.push(row.clone());
                browse.push(row);
            }
            if !browse.is_empty() {
                sections.push(PickerSection {
                    label: "可访问任务".into(),
                    rows: browse,
                });
            }
        }
    } else {
        let ql = q.to_lowercase();
        let mut rows: Vec<PickerRow> = Vec::new();
        for task in &catalog.tasks {
            if rows.len() >= MAX_ROWS {
                break;
            }
            if !candidate_ok(task) {
                continue;
            }
            let (leaf, path) = catalog.project_path(task.project_id);
            let id_text = task
                .identifier
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("#{}", task.id));
            let haystack = format!(
                "{} {} {} {} {} #{}",
                task.title, leaf, path, id_text, task.id, task.id
            )
            .to_lowercase();
            let matches = haystack.contains(&ql)
                || ql
                    .strip_prefix('#')
                    .map(|num| task.id.to_string() == num || id_text.eq_ignore_ascii_case(q.trim()))
                    .unwrap_or(false);
            if !matches {
                continue;
            }
            let is_current = Some(task.id) == current_id;
            let row = make_row(task, is_current, false);
            flat.push(row.clone());
            rows.push(row);
        }
        if !rows.is_empty() {
            sections.push(PickerSection {
                label: "搜索结果".into(),
                rows,
            });
        }
    }

    let footer_loading = if q.is_empty() {
        catalog.maybe_incomplete() && catalog.tasks.is_empty()
    } else {
        catalog.maybe_incomplete() && flat.len() < MAX_ROWS
    };

    let empty_text = if flat.is_empty() {
        Some(if catalog.loading {
            "正在加载任务…".to_string()
        } else if let Some(err) = &catalog.last_error {
            if catalog.tasks.is_empty() {
                format!("无法读取任务：{}", truncate_text(err, 90))
            } else {
                "没有匹配的任务".to_string()
            }
        } else if !q.is_empty() {
            "没有匹配的任务".to_string()
        } else if !state.configured {
            "尚未连接 Vikunja".to_string()
        } else if catalog.tasks.is_empty() {
            "暂无可用任务，请确认项目与任务权限".to_string()
        } else {
            "没有可用的候选任务（可能被搜索范围或完成状态过滤）".to_string()
        })
    } else {
        None
    };

    let mut height = PAD_TOP + SEARCH_H + SEARCH_MB + PAD_BOTTOM;
    if sections.is_empty() {
        height += EMPTY_H;
    } else {
        for section in &sections {
            height += LABEL_H + section.rows.len() as f32 * ROW_H;
        }
    }
    if footer_loading {
        height += FOOTER_H;
    }

    PickerModel {
        sections,
        flat,
        height,
        empty_text,
        footer_loading,
    }
}

pub fn estimate_height(state: &AppState, query: &str) -> f32 {
    build_model(state, query).height
}

pub struct PickerView {
    state: Entity<AppState>,
    input: Entity<TextInput>,
    focus_handle: FocusHandle,
    selected: usize,
    applied_query: String,
    debounce_seq: u64,
    last_height: f32,
    bar_hwnd: Option<isize>,
    self_hwnd: Option<isize>,
    seen_active: bool,
    flat_ids: Vec<i64>,
}

impl PickerView {
    pub fn new(state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| TextInput::new("搜索任务、项目或 #编号", false, cx));
        let focus_handle = cx.focus_handle();
        let input_focus = input.read(cx).focus_handle();
        window.focus(&input_focus, cx);

        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&input, |this, _input, _event: &TextInputEvent, cx| {
            this.on_input_changed(cx);
        })
        .detach();

        let bar_hwnd = state.read(cx).windows.bar.and_then(|handle| {
            handle
                .update(cx, |_, window, _| platform::hwnd_of(window))
                .ok()
                .flatten()
        });
        let self_hwnd = platform::hwnd_of(window);
        let seen_active = window.is_window_active();
        let last_height = build_model(state.read(cx), "").height;

        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.seen_active = true;
            } else if this.seen_active {
                let menu_open = this.state.read(cx).menu_open_for.is_some();
                if !menu_open {
                    let state = this.state.clone();
                    let _ = state.update(cx, |s, cx| s.close_picker(cx));
                }
            }
        })
        .detach();

        Self {
            state,
            input,
            focus_handle,
            selected: 0,
            applied_query: String::new(),
            debounce_seq: 0,
            last_height,
            bar_hwnd,
            self_hwnd,
            seen_active,
            flat_ids: Vec::new(),
        }
    }

    fn on_input_changed(&mut self, cx: &mut Context<Self>) {
        self.debounce_seq = self.debounce_seq.wrapping_add(1);
        let seq = self.debounce_seq;
        cx.spawn(async move |this, cx| {
            // 200 ms debounce before applying the query; stale sequences are dropped.
            cx.background_executor().timer(Duration::from_millis(200)).await;
            let _ = this.update(cx, |view, cx| {
                if view.debounce_seq == seq {
                    view.applied_query = view.input.read(cx).content().to_string();
                    view.selected = 0;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn apply_selected(&mut self, cx: &mut Context<Self>) {
        if self.input.read(cx).is_composing() {
            // Never switch tasks while the IME candidate window is active.
            return;
        }
        let Some(task_id) = self.flat_ids.get(self.selected).copied() else {
            return;
        };
        let state = self.state.clone();
        let _ = state.update(cx, |s, cx| s.select_task(task_id, cx));
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.input.read(cx).is_composing() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let len = self.flat_ids.len();
        match key {
            "escape" => {
                let state = self.state.clone();
                let _ = state.update(cx, |s, cx| s.close_picker(cx));
            }
            "down" if len > 0 => {
                self.selected = (self.selected + 1) % len;
                cx.notify();
            }
            "up" if len > 0 => {
                self.selected = if self.selected == 0 { len - 1 } else { self.selected - 1 };
                cx.notify();
            }
            "enter" => self.apply_selected(cx),
            _ => {}
        }
    }
}

impl Render for PickerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = {
            let state = self.state.read(cx);
            build_model(state, &self.applied_query)
        };
        self.flat_ids = model.flat.iter().map(|row| row.task_id).collect();
        if self.flat_ids.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.flat_ids.len() {
            self.selected = self.flat_ids.len() - 1;
        }

        // Keep the popup attached to the bar when the result count changes.
        // Resize asynchronously: SetWindowPos inside render would re-enter
        // GPUI's owned App borrow through WM_SIZE.
        if (model.height - self.last_height).abs() > 0.5 {
            if let (Some(hwnd), Some(bar)) = (self.self_hwnd, self.bar_hwnd) {
                let height = model.height;
                crate::app::schedule_window_op(cx.foreground_executor(), move || {
                    if let Some(place) =
                        platform::place_popup_vertical(bar, PICKER_WIDTH, height, 6.0)
                    {
                        platform::move_resize_window_logical(
                            hwnd,
                            place.x,
                            place.y,
                            PICKER_WIDTH,
                            height,
                            place.scale,
                        );
                    }
                });
            }
            self.last_height = model.height;
        }

        let search_box = div()
            .id("picker-search")
            .h(px(SEARCH_H))
            .mb(px(SEARCH_MB))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .rounded(px(9.0))
            .bg(rgb(theme::input_bg()))
            .border_1()
            .border_color(rgb(theme::accent()))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, window, cx| {
                let fh = this.input.read(cx).focus_handle();
                window.focus(&fh, cx);
            }))
            .child(icons::icon(icons::SEARCH, 18.0, theme::text_muted()))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(14.0))
                    .line_height(px(20.0))
                    .text_color(rgb(theme::text()))
                    .child(self.input.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb(theme::border()))
                    .text_size(px(11.0))
                    .text_color(rgb(theme::text_dim()))
                    .child("Esc"),
            );

        let mut children: Vec<gpui::AnyElement> = vec![search_box.into_any_element()];
        let mut flat_index = 0usize;
        for section in &model.sections {
            children.push(
                div()
                    .h(px(LABEL_H))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .text_size(px(12.0))
                    .text_color(rgb(theme::text_dim()))
                    .child(section.label.clone())
                    .into_any_element(),
            );
            for row in &section.rows {
                let idx = flat_index;
                flat_index += 1;
                let is_current = row.is_current;
                let selected = self.selected == idx;
                let mut row_el = div()
                    .id(("picker-row", idx))
                    .h(px(ROW_H))
                    .px(px(8.0))
                    .rounded(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .cursor_pointer()
                    .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _window, cx| {
                        if this.selected != idx {
                            this.selected = idx;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _: &MouseDownEvent, _window, cx| {
                        this.selected = idx;
                        this.apply_selected(cx);
                    }));
                if is_current {
                    row_el = row_el.bg(rgb(theme::selected_row()));
                } else if selected {
                    row_el = row_el.bg(rgb(theme::hover_row()));
                }
                row_el = row_el
                    .child(
                        div()
                            .size(px(8.0))
                            .flex_none()
                            .rounded(px(4.0))
                            .bg(rgb(row.color.unwrap_or(theme::text_dim()))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(14.0))
                            .text_color(rgb(if is_current { theme::accent() } else { theme::text() }))
                            .child(row.title.clone()),
                    );
                if row.hint_switch {
                    row_el = row_el.child(
                        div()
                            .flex_none()
                            .text_size(px(11.0))
                            .text_color(rgb(theme::accent()))
                            .child("切换并开始"),
                    );
                }
                row_el = row_el.child(
                    div()
                        .flex_none()
                        .max_w(px(150.0))
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(rgb(row.right_color.unwrap_or(if selected {
                            theme::text_muted()
                        } else {
                            theme::text_dim()
                        })))
                        .child(row.meta.clone()),
                );
                children.push(row_el.into_any_element());
            }
        }
        if let Some(empty_text) = &model.empty_text {
            children.push(
                div()
                    .h(px(EMPTY_H))
                    .px(px(10.0))
                    .flex()
                    .items_center()
                    .text_size(px(13.0))
                    .text_color(rgb(theme::text_muted()))
                    .child(empty_text.clone())
                    .into_any_element(),
            );
        }
        if model.footer_loading {
            children.push(
                div()
                    .h(px(FOOTER_H))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(11.0))
                    .text_color(rgb(theme::text_dim()))
                    .child(icons::icon(icons::SYNC, 12.0, theme::text_dim()))
                    .child("正在后台更新任务列表…")
                    .into_any_element(),
            );
        }

        div()
            .id("picker-root")
            .size_full()
            .flex()
            .flex_col()
            .px(px(10.0))
            .pt(px(PAD_TOP))
            .pb(px(PAD_BOTTOM))
            .bg(rgb(theme::bar_bg()))
            .font_family(theme::FONT_UI)
            .text_size(px(14.0))
            .text_color(rgb(theme::text()))
            .key_context("Picker")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .children(children)
    }
}
