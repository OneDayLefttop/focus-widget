//! Popup bubble used for hover hints on the resident bar.

use gpui::{Context, IntoElement, Render, Window, div, prelude::*, px, rgb};

use crate::ui::theme;

pub const TOOLTIP_WIDTH: f32 = 340.0;
const PAD_X: f32 = 10.0;
const PAD_Y: f32 = 8.0;
const LINE_HEIGHT: f32 = 17.0;
const LINE_GAP: f32 = 4.0;
const FONT_SIZE: f32 = 12.0;

fn visual_width(text: &str) -> f32 {
    text.chars()
        .map(|ch| if ch.is_ascii() { 0.56 } else { 1.0 })
        .sum::<f32>()
        * FONT_SIZE
}

fn wrapped_lines(text: &str) -> f32 {
    let inner = TOOLTIP_WIDTH - PAD_X * 2.0;
    (visual_width(text) / inner).ceil().max(1.0)
}

/// Estimated window size for a list of tooltip lines. The width is fixed so
/// the bubble stays readable; the height follows wrapped line count.
pub fn tooltip_size(lines: &[(String, u32)]) -> (f32, f32) {
    if lines.is_empty() {
        return (TOOLTIP_WIDTH, 36.0);
    }
    let mut height = PAD_Y * 2.0;
    for (index, (line, _)) in lines.iter().enumerate() {
        height += wrapped_lines(line) * LINE_HEIGHT;
        if index + 1 < lines.len() {
            height += LINE_GAP;
        }
    }
    (TOOLTIP_WIDTH, height.max(36.0))
}

pub struct TooltipView {
    lines: Vec<(String, u32)>,
}

impl TooltipView {
    pub fn new(lines: Vec<(String, u32)>) -> Self {
        Self { lines }
    }

    pub fn set_lines(&mut self, lines: Vec<(String, u32)>, cx: &mut Context<Self>) {
        self.lines = lines;
        cx.notify();
    }
}

impl Render for TooltipView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("tooltip-root")
            .size_full()
            .flex()
            .flex_col()
            .gap(px(LINE_GAP))
            .px(px(PAD_X))
            .py(px(PAD_Y))
            .bg(rgb(theme::TOOLTIP_BG))
            .border_1()
            .border_color(rgb(theme::BORDER))
            .font_family(theme::FONT_UI)
            .text_size(px(FONT_SIZE))
            .text_color(rgb(theme::TEXT))
            .children(self.lines.iter().map(|(line, color)| {
                div()
                    .w_full()
                    .text_color(rgb(*color))
                    .whitespace_normal()
                    .child(line.clone())
            }))
    }
}
