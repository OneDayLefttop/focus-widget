//! Popup context menu (bar right-click menu and text input edit menu).

use gpui::{
    AnyWindowHandle, AppContext, Context, Entity, FocusHandle, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, Point, Pixels, Render, Window, div, prelude::*,
    px, rgb,
};

use crate::app::{AppState, AppStateGlobal};
use crate::platform;
use crate::ui::icons;
use crate::ui::text_input::TextInput;
use crate::ui::theme;

pub struct MenuAction {
    pub label: String,
    pub shortcut: Option<String>,
    pub icon: Option<&'static [u8]>,
    pub checked: bool,
    pub disabled: bool,
    pub danger: bool,
    pub separator_before: bool,
    pub on_click: Box<dyn Fn(&mut Window, &mut gpui::App)>,
}

// Multiples of 4 keep the popup on whole physical pixels at common DPI scales.
const ITEM_HEIGHT: f32 = 36.0;
const SEP_HEIGHT: f32 = 8.0;
const PADDING_Y: f32 = 4.0;

pub fn menu_height(items: &[MenuAction]) -> f32 {
    PADDING_Y * 2.0
        + items
            .iter()
            .map(|item| ITEM_HEIGHT + if item.separator_before { SEP_HEIGHT } else { 0.0 })
            .sum::<f32>()
}

pub struct MenuView {
    state: Entity<AppState>,
    items: Vec<MenuAction>,
    selected: Option<usize>,
    owner: Option<AnyWindowHandle>,
    focus_handle: FocusHandle,
    seen_active: bool,
    finished: bool,
}

impl MenuView {
    pub fn new(
        state: Entity<AppState>,
        items: Vec<MenuAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let owner = state.read(cx).menu_open_for;
        let selected = items.iter().position(|item| !item.disabled);
        let seen_active = window.is_window_active();
        window.focus(&focus_handle, cx);
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.seen_active = true;
            } else if this.seen_active && !this.finished {
                this.dismiss(window, cx);
            }
        })
        .detach();
        Self {
            state,
            items,
            selected,
            owner,
            focus_handle,
            seen_active,
            finished: false,
        }
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let owner = self.owner;
        let state = self.state.clone();
        let _ = state.update(cx, |s, cx| s.on_menu_closed(owner, cx));
        window.remove_window();
    }

    fn invoke(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.finished {
            return;
        }
        let Some(item) = self.items.get(index) else { return };
        if item.disabled {
            return;
        }
        self.finished = true;
        let owner = self.owner;
        let state = self.state.clone();
        let _ = state.update(cx, |s, cx| s.on_menu_closed(owner, cx));
        if let Some(slot) = self.items.get_mut(index) {
            let callback = std::mem::replace(&mut slot.on_click, Box::new(|_, _| {}));
            callback(window, cx);
        }
        window.remove_window();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let enabled: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| !item.disabled)
            .map(|(idx, _)| idx)
            .collect();
        if enabled.is_empty() {
            return;
        }
        let current = self
            .selected
            .and_then(|s| enabled.iter().position(|idx| *idx == s))
            .unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(enabled.len() as isize) as usize;
        self.selected = Some(enabled[next]);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match key {
            "escape" => self.dismiss(window, cx),
            "enter" => {
                if let Some(index) = self.selected {
                    self.invoke(index, window, cx);
                }
            }
            "up" => self.move_selection(-1, cx),
            "down" => self.move_selection(1, cx),
            _ => {}
        }
    }
}

impl Render for MenuView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut children: Vec<gpui::AnyElement> = Vec::new();
        for index in 0..self.items.len() {
            let item = &self.items[index];
            let selected = self.selected == Some(index) && !item.disabled;
            let disabled = item.disabled;
            let danger = item.danger;
            let checked = item.checked;
            let icon = item.icon;
            let label = item.label.clone();
            let shortcut = item.shortcut.clone();
            let separator_before = item.separator_before;

            if separator_before {
                children.push(
                    div()
                        .h(px(SEP_HEIGHT))
                        .px(px(12.0))
                        .flex()
                        .items_center()
                        .child(div().w_full().h(px(1.0)).bg(rgb(theme::BORDER)))
                        .into_any_element(),
                );
            }

            let label_color = if disabled {
                theme::TEXT_DIM
            } else if danger {
                theme::DANGER
            } else {
                theme::TEXT
            };

            let left_icon: gpui::AnyElement = if checked {
                icons::icon(icons::CHECK, 16.0, theme::ACCENT).into_any_element()
            } else if let Some(icon_data) = icon {
                icons::icon(icon_data, 16.0, if disabled { theme::TEXT_DIM } else { theme::TEXT })
                    .into_any_element()
            } else {
                div().size(px(16.0)).into_any_element()
            };

            let mut row = div()
                .id(("menu-item", index))
                .h(px(ITEM_HEIGHT))
                .mx(px(4.0))
                .px(px(10.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .gap(px(10.0))
                .text_size(px(14.0))
                .text_color(rgb(label_color));
            if selected {
                row = row.bg(rgb(theme::HOVER_ROW));
            }
            if !disabled {
                row = row.cursor_pointer();
                row = row
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            this.invoke(index, window, cx);
                        }),
                    )
                    .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _window, cx| {
                        if this.selected != Some(index) && !this.items[index].disabled {
                            this.selected = Some(index);
                            cx.notify();
                        }
                    }));
            }
            row = row
                .child(left_icon)
                .child(div().flex_1().min_w(px(0.0)).truncate().child(label));
            if let Some(shortcut) = shortcut {
                row = row.child(
                    div()
                        .flex_none()
                        .text_size(px(12.0))
                        .text_color(rgb(theme::TEXT_DIM))
                        .child(shortcut),
                );
            }
            children.push(row.into_any_element());
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .py(px(PADDING_Y))
            .bg(rgb(theme::ELEVATED_BG))
            .border_1()
            .border_color(rgb(theme::BORDER))
            .font_family(theme::FONT_UI)
            .key_context("Menu")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .children(children)
    }
}

/// Open the edit context menu (cut/copy/paste/select all) for a text input.
pub fn open_text_input_menu<C: AppContext>(
    input: Entity<TextInput>,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut C,
) {
    let owner = window.window_handle();
    let owner_hwnd = platform::hwnd_of(window);
    let state = AppState::global(cx);
    state.update(cx, |s, cx| {
        s.open_text_menu(input, owner, owner_hwnd, position, cx);
    });
}
