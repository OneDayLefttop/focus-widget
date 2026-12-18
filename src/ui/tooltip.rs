//! Popup bubble used for hover hints on the resident bar.

use gpui::{
    Context, IntoElement, Pixels, Render, TextRun, Window, WindowTextSystem, div, prelude::*, px,
    rgb,
};

use crate::ui::theme;

const PAD_X: f32 = 10.0;
const PAD_Y: f32 = 8.0;
const BORDER: f32 = 1.0;
const LINE_HEIGHT: f32 = 18.0;
const LINE_GAP: f32 = 4.0;
const FONT_SIZE: f32 = 12.0;
const MIN_WIDTH: f32 = 180.0;
const MAX_WIDTH: f32 = 480.0;

fn measure_line(
    text_system: &WindowTextSystem,
    font: &gpui::Font,
    text: &str,
    wrap_width: Option<Pixels>,
) -> Option<(f32, usize)> {
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = text_system
        .shape_text(
            text.to_string().into(),
            px(FONT_SIZE),
            std::slice::from_ref(&run),
            wrap_width,
            None,
        )
        .ok()?;
    let mut width = 0.0f32;
    let mut lines = 0usize;
    for wrapped in shaped {
        width = width.max(f32::from(wrapped.width()));
        let height = wrapped.size(px(LINE_HEIGHT)).height;
        lines += (f32::from(height) / LINE_HEIGHT).round().max(1.0) as usize;
    }
    Some((width, lines.max(1)))
}

/// Measure the bubble from its content: the width follows the longest line
/// (clamped so it stays readable), and the height follows the exact wrapped
/// line count reported by GPUI's text system.
pub fn tooltip_size(lines: &[(String, u32)], text_system: &WindowTextSystem) -> (f32, f32) {
    if lines.is_empty() {
        return (MIN_WIDTH, 36.0);
    }
    let font = gpui::font(theme::FONT_UI);
    let mut natural_width = 0.0f32;
    for (line, _) in lines {
        if let Some((width, _)) = measure_line(text_system, &font, line, None) {
            natural_width = natural_width.max(width);
        }
    }
    let width = (natural_width + PAD_X * 2.0 + BORDER * 2.0).clamp(MIN_WIDTH, MAX_WIDTH);
    let inner_width = (width - PAD_X * 2.0 - BORDER * 2.0).max(1.0);
    let mut content_height = 0.0f32;
    for (index, (line, _)) in lines.iter().enumerate() {
        let line_count = match measure_line(text_system, &font, line, Some(px(inner_width))) {
            Some((_, count)) => count,
            None => (line.chars().count() as f32 / 20.0).ceil().max(1.0) as usize,
        };
        content_height += line_count as f32 * LINE_HEIGHT;
        if index + 1 < lines.len() {
            content_height += LINE_GAP;
        }
    }
    let height = PAD_Y * 2.0 + BORDER * 2.0 + content_height;
    (width, height.max(36.0))
}

/// Rough fallback used only if the bar window cannot be queried for text
/// measurement.
pub fn fallback_tooltip_size(lines: &[(String, u32)]) -> (f32, f32) {
    if lines.is_empty() {
        return (MIN_WIDTH, 36.0);
    }
    let natural = lines
        .iter()
        .map(|(line, _)| {
            line.chars()
                .map(|ch| if ch.is_ascii() { 0.56 } else { 1.0 })
                .sum::<f32>()
                * FONT_SIZE
        })
        .fold(0.0f32, f32::max);
    let width = (natural + PAD_X * 2.0 + BORDER * 2.0).clamp(MIN_WIDTH, MAX_WIDTH);
    let inner = (width - PAD_X * 2.0 - BORDER * 2.0).max(1.0);
    let mut height = PAD_Y * 2.0 + BORDER * 2.0;
    for (index, (line, _)) in lines.iter().enumerate() {
        let line_width = line
            .chars()
            .map(|ch| if ch.is_ascii() { 0.56 } else { 1.0 })
            .sum::<f32>()
            * FONT_SIZE;
        height += (line_width / inner).ceil().max(1.0) * LINE_HEIGHT;
        if index + 1 < lines.len() {
            height += LINE_GAP;
        }
    }
    (width, height.max(36.0))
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
            .bg(rgb(theme::tooltip_bg()))
            .border_1()
            .border_color(rgb(theme::border()))
            .font_family(theme::FONT_UI)
            .text_size(px(FONT_SIZE))
            .line_height(px(LINE_HEIGHT))
            .text_color(rgb(theme::text()))
            .children(self.lines.iter().map(|(line, color)| {
                div()
                    .w_full()
                    .text_color(rgb(*color))
                    .whitespace_normal()
                    .child(line.clone())
            }))
    }
}
