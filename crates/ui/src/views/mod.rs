pub mod chrome;
pub mod scopes_plugin;
pub mod settings;
pub mod sleeve;
pub mod transport_plugin;

use flowi::{
    Color, CornerRadius, FontId, Item, ItemFlags, Layout, LayoutBorder, LayoutChildAlignment,
    LayoutConfig, LayoutDirection, LayoutId, LayoutPadding, LayoutSizing, Overflow, Text,
    TextConfig, TextVAlign, fit, fixed, grow,
};

pub fn container<'a, R>(
    id: impl Into<LayoutId<'a>>,
    config: LayoutConfig,
    body: impl FnOnce() -> R,
) -> R {
    Layout::start(id);
    Layout::configure(config);
    let out = body();
    Layout::end();
    out
}

pub fn container_auto<R>(config: LayoutConfig, body: impl FnOnce() -> R) -> R {
    Layout::start_auto();
    Layout::configure(config);
    let out = body();
    Layout::end();
    out
}

pub fn text_ui(text: &str, font: Option<FontId>, size: u16, color: Color) {
    Text::styled(
        text,
        TextConfig {
            font,
            font_size: size,
            color,
            valign: TextVAlign::Center,
            no_wrap: true,
            overflow: Overflow::Elide,
            ..TextConfig::default()
        },
    );
}

pub fn text_tracked(
    text: &str,
    font: Option<FontId>,
    size: u16,
    color: Color,
    letter_spacing: u16,
) {
    Text::styled(
        text,
        TextConfig {
            font,
            font_size: size,
            color,
            letter_spacing,
            valign: TextVAlign::Center,
            no_wrap: true,
            overflow: Overflow::Elide,
            ..TextConfig::default()
        },
    );
}

#[derive(Clone, Copy)]
pub struct PillStyle {
    pub font: Option<FontId>,
    pub font_size: u16,
    pub bg: Color,
    pub border: Color,
    pub text_color: Color,
    pub pad_h: u16,
    pub pad_v: u16,
    pub radius: f32,
}

pub const fn toggle_pill_colors(
    active: bool,
    p: &crate::theme::Palette,
    inactive_bg: Color,
    inactive_border: Color,
    inactive_text: Color,
) -> (Color, Color, Color) {
    if active {
        (p.accent, p.accent, p.canvas)
    } else {
        (inactive_bg, inactive_border, inactive_text)
    }
}

pub fn clickable_pill(id: &str, label: &str, style: PillStyle) -> bool {
    let mut clicked = false;
    container(
        id,
        LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: fit!(),
                height: fit!(),
            },
            padding: LayoutPadding {
                left: style.pad_h,
                right: style.pad_h,
                top: style.pad_v,
                bottom: style.pad_v,
            },
            child_alignment: LayoutChildAlignment::CENTER,
            color: style.bg,
            radius: CornerRadius::uniform(style.radius),
            border: LayoutBorder::solid(style.border, flowi::BorderWidthConfig::all(1)),
            ..LayoutConfig::default()
        },
        || {
            if Item::behavior(id, ItemFlags::CLICKABLE).clicked {
                clicked = true;
            }
            text_ui(label, style.font, style.font_size, style.text_color);
        },
    );
    clicked
}

pub fn spacer_grow() {
    container_auto(
        LayoutConfig {
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(1.0),
            },
            ..LayoutConfig::default()
        },
        || {},
    );
}

pub fn vspacer_grow() {
    container_auto(
        LayoutConfig {
            sizing: LayoutSizing {
                width: fixed!(1.0),
                height: grow!(),
            },
            ..LayoutConfig::default()
        },
        || {},
    );
}

pub fn hdivider(color: Color) {
    container_auto(
        LayoutConfig {
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(1.0),
            },
            color,
            ..LayoutConfig::default()
        },
        || {},
    );
}
