use flowi::{
    BorderWidthConfig, Button, ButtonConfig, Clipboard, CornerRadius, Layout, LayoutAlignmentX,
    LayoutAlignmentY, LayoutBorder, LayoutChildAlignment, LayoutConfig, LayoutDirection,
    LayoutPadding, LayoutSizing, LayoutSizingAxis, Overflow, Scroll, ScrollAreaConfig, Spacer,
    Text, TextConfig, TextVAlign, UiInput, WidgetConfig, fit, fixed, grow,
};
use retrovert_ui_service::host::UiCoreHost;
use retrovert_ui_service::sys::{
    UiContainerConfig, UiFilePickerResult, UiFontRole, UiLayoutDirection, UiOverlayDrawerConfig,
    UiPalette, UiPanelConfig, UiScrollAreaConfig, UiSignal, UiSizeMode, UiTextConfig,
};

use super::{HostHandle, ScopeKind, clamp_px, clamp_u16, unpack_rgba};

pub(crate) struct CoreHost {
    state: HostHandle,
}

impl CoreHost {
    pub(crate) fn new(state: HostHandle) -> Self {
        Self { state }
    }
}

fn map_signal(sig: flowi::Signal) -> UiSignal {
    UiSignal {
        clicked: sig.clicked,
        hovered: sig.hovered,
        focused: sig.focused,
        activated: sig.activated,
        double_clicked: sig.double_clicked,
        right_clicked: sig.right_clicked,
        pressed: sig.pressed,
        released: sig.released,
    }
}

fn sizing_axis(mode: u32, fixed_px: f32) -> LayoutSizingAxis {
    if mode == UiSizeMode::Fit as u32 {
        fit!()
    } else if mode == UiSizeMode::Fixed as u32 {
        fixed!(clamp_px(fixed_px))
    } else {
        grow!()
    }
}

impl UiCoreHost for CoreHost {
    fn text(&mut self, text: &str) {
        let color = unpack_rgba(self.state.0.borrow().palette.text_primary);
        let font = self.state.0.borrow().ui_font;
        Text::styled(
            text,
            TextConfig {
                font,
                color,
                valign: TextVAlign::Center,
                ..TextConfig::default()
            },
        );
    }

    fn text_colored(&mut self, text: &str, color_rgba: u32) {
        let (font, fallback) = {
            let st = self.state.0.borrow();
            (st.ui_font, st.palette.text_primary)
        };
        let color = unpack_rgba(if color_rgba == 0 {
            fallback
        } else {
            color_rgba
        });
        Text::styled(
            text,
            TextConfig {
                font,
                color,
                valign: TextVAlign::Center,
                ..TextConfig::default()
            },
        );
    }

    fn text_styled(&mut self, text: &str, config: UiTextConfig) {
        let (font, fallback) = {
            let st = self.state.0.borrow();
            let font = if config.font_role == UiFontRole::Mono as u32 {
                st.mono_font.or(st.ui_font)
            } else if config.font_role == UiFontRole::Display as u32 {
                st.display_font.or(st.ui_font)
            } else {
                st.ui_font
            };
            (font, st.palette.text_primary)
        };
        let color = unpack_rgba(if config.color_rgba == 0 {
            fallback
        } else {
            config.color_rgba
        });
        let font_size = clamp_u16(config.font_size).min(256);
        let letter_spacing = clamp_u16(config.letter_spacing);
        Text::styled(
            text,
            TextConfig {
                font,
                font_size,
                color,
                letter_spacing,
                valign: TextVAlign::Center,
                no_wrap: config.elide,
                overflow: if config.elide {
                    Overflow::Elide
                } else {
                    Overflow::Clip
                },
                ..TextConfig::default()
            },
        );
    }

    fn text_mono_colored(&mut self, text: &str, color_rgba: u32) {
        self.text_styled(
            text,
            UiTextConfig {
                color_rgba,
                font_role: UiFontRole::Mono as u32,
                ..UiTextConfig::default()
            },
        );
    }

    fn button(&mut self, label: &str) -> UiSignal {
        let id = self.state.0.borrow_mut().next_id("btn", label);
        let sig = Button::styled(
            label,
            ButtonConfig {
                height: 24.0,
                padding_h: 10.0,
                padding_v: 2.0,
                corner_radius: 4.0,
                widget: WidgetConfig {
                    id_override: &id,
                    ..WidgetConfig::default()
                },
                ..ButtonConfig::default()
            },
        );
        map_signal(sig)
    }

    fn button_toggle(&mut self, label: &str, selected: bool) -> UiSignal {
        let id = self.state.0.borrow_mut().next_id("tbtn", label);
        let sig = Button::styled(
            label,
            ButtonConfig {
                height: 24.0,
                padding_h: 10.0,
                padding_v: 2.0,
                corner_radius: 4.0,
                selected,
                widget: WidgetConfig {
                    id_override: &id,
                    ..WidgetConfig::default()
                },
                ..ButtonConfig::default()
            },
        );
        map_signal(sig)
    }

    fn begin_row(&mut self, config: UiContainerConfig) {
        self.state.0.borrow_mut().scopes.push(ScopeKind::Row);
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: grow!(),
                height: fit!(),
            },
            child_gap: clamp_u16(config.gap),
            padding: LayoutPadding::from(clamp_u16(config.padding)),
            child_alignment: LayoutChildAlignment {
                x: LayoutAlignmentX::Left,
                y: LayoutAlignmentY::Center,
            },
            ..LayoutConfig::default()
        });
    }

    fn end_row(&mut self) {
        if self.state.0.borrow_mut().pop_matching(ScopeKind::Row) {
            Layout::end();
        }
    }

    fn begin_column(&mut self, config: UiContainerConfig) {
        self.state.0.borrow_mut().scopes.push(ScopeKind::Column);
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            direction: LayoutDirection::TopToBottom,
            sizing: LayoutSizing {
                width: grow!(),
                height: grow!(),
            },
            child_gap: clamp_u16(config.gap),
            padding: LayoutPadding::from(clamp_u16(config.padding)),
            ..LayoutConfig::default()
        });
    }

    fn end_column(&mut self) {
        if self.state.0.borrow_mut().pop_matching(ScopeKind::Column) {
            Layout::end();
        }
    }

    fn begin_panel(&mut self, config: UiPanelConfig) {
        self.state.0.borrow_mut().scopes.push(ScopeKind::Panel);
        let direction = if config.direction == UiLayoutDirection::Row as u32 {
            LayoutDirection::LeftToRight
        } else {
            LayoutDirection::TopToBottom
        };
        let border = if config.border_rgba == 0 {
            LayoutBorder::default()
        } else {
            LayoutBorder::solid(unpack_rgba(config.border_rgba), BorderWidthConfig::all(1))
        };
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            direction,
            sizing: LayoutSizing {
                width: sizing_axis(config.width_mode, config.width),
                height: sizing_axis(config.height_mode, config.height),
            },
            child_gap: clamp_u16(config.gap),
            padding: LayoutPadding::from(clamp_u16(config.padding)),
            color: if config.bg_rgba == 0 {
                flowi::Color::TRANSPARENT
            } else {
                unpack_rgba(config.bg_rgba)
            },
            radius: CornerRadius::uniform(clamp_px(config.corner_radius)),
            border,
            ..LayoutConfig::default()
        });
    }

    fn end_panel(&mut self) {
        if self.state.0.borrow_mut().pop_matching(ScopeKind::Panel) {
            Layout::end();
        }
    }

    fn begin_scroll_area(&mut self, config: UiScrollAreaConfig) {
        let id = self.state.0.borrow_mut().next_id("scroll", "area");
        self.state.0.borrow_mut().scopes.push(ScopeKind::ScrollArea);
        Scroll::area_begin(
            id.as_str(),
            ScrollAreaConfig {
                sizing: LayoutSizing {
                    width: sizing_axis(config.width_mode, config.width),
                    height: sizing_axis(config.height_mode, config.height),
                },
                child_gap: clamp_u16(config.gap),
                padding: LayoutPadding::from(clamp_u16(config.padding)),
                background_color: if config.bg_rgba == 0 {
                    flowi::Color::TRANSPARENT
                } else {
                    unpack_rgba(config.bg_rgba)
                },
                show_scrollbar: config.show_scrollbar,
                ..ScrollAreaConfig::default()
            },
        );
    }

    fn end_scroll_area(&mut self) {
        if self
            .state
            .0
            .borrow_mut()
            .pop_matching(ScopeKind::ScrollArea)
        {
            Scroll::area_end();
        }
    }

    fn begin_overlay_drawer(&mut self, config: UiOverlayDrawerConfig) {
        let (bg_fallback, border_fallback) = {
            let st = self.state.0.borrow();
            (st.palette.surface_overlay, st.palette.border)
        };
        self.state
            .0
            .borrow_mut()
            .scopes
            .push(ScopeKind::OverlayDrawer);
        let width = if config.width.is_finite() && config.width > 0.0 {
            fixed!(clamp_px(config.width))
        } else {
            fit!()
        };
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            sizing: LayoutSizing {
                width,
                height: grow!(),
            },
            child_gap: clamp_u16(config.gap),
            padding: LayoutPadding::from(clamp_u16(config.padding)),
            color: unpack_rgba(if config.bg_rgba == 0 {
                bg_fallback
            } else {
                config.bg_rgba
            }),
            border: LayoutBorder::solid(
                unpack_rgba(if config.border_rgba == 0 {
                    border_fallback
                } else {
                    config.border_rgba
                }),
                BorderWidthConfig::all(1),
            ),
            ..LayoutConfig::default()
        });
    }

    fn end_overlay_drawer(&mut self) {
        if self
            .state
            .0
            .borrow_mut()
            .pop_matching(ScopeKind::OverlayDrawer)
        {
            Layout::end();
        }
    }

    fn spacer(&mut self) {
        Spacer::new(8.0);
    }

    fn flex_spacer(&mut self) {
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(1.0),
            },
            ..LayoutConfig::default()
        });
        Layout::end();
    }

    fn separator(&mut self) {
        let color = unpack_rgba(self.state.0.borrow().palette.border);
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(1.0),
            },
            color,
            ..LayoutConfig::default()
        });
        Layout::end();
    }

    fn palette(&mut self) -> UiPalette {
        self.state.0.borrow().palette
    }

    fn content_width(&mut self) -> f32 {
        self.state.0.borrow().content_width
    }

    fn set_clipboard_text(&mut self, text: &str) -> bool {
        if text.is_empty() || text.contains('\0') {
            return false;
        }
        Clipboard::set_text(text)
    }

    fn key_modifiers(&mut self) -> u32 {
        UiInput::keyboard_modifiers().bits() & 0x0f
    }

    fn request_file_picker(&mut self, _title: &str) -> u64 {
        0
    }

    unsafe fn poll_file_picker(
        &mut self,
        _request_id: u64,
        _out_buf: *mut u8,
        _out_cap: u64,
    ) -> UiFilePickerResult {
        UiFilePickerResult::default()
    }

    fn push_id(&mut self, id: &str) {
        let mut st = self.state.0.borrow_mut();
        st.scopes.push(ScopeKind::Id);
        st.id_stack.push(id.to_owned());
    }

    fn push_id_index(&mut self, id: &str, index: u32) {
        let mut st = self.state.0.borrow_mut();
        st.scopes.push(ScopeKind::Id);
        st.id_stack.push(format!("{id}_{index}"));
    }

    fn pop_id(&mut self) {
        let mut st = self.state.0.borrow_mut();
        if st.pop_matching(ScopeKind::Id) {
            st.id_stack.pop();
        }
    }

    fn button_named(&mut self, id: &str, label: &str) -> UiSignal {
        let scoped = self.state.0.borrow_mut().next_id("btn", id);
        let sig = Button::styled(
            label,
            ButtonConfig {
                height: 24.0,
                padding_h: 10.0,
                padding_v: 2.0,
                corner_radius: 4.0,
                widget: WidgetConfig {
                    id_override: &scoped,
                    ..WidgetConfig::default()
                },
                ..ButtonConfig::default()
            },
        );
        map_signal(sig)
    }

    fn button_toggle_named(&mut self, id: &str, label: &str, selected: bool) -> UiSignal {
        let scoped = self.state.0.borrow_mut().next_id("tbtn", id);
        let sig = Button::styled(
            label,
            ButtonConfig {
                height: 24.0,
                padding_h: 10.0,
                padding_v: 2.0,
                corner_radius: 4.0,
                selected,
                widget: WidgetConfig {
                    id_override: &scoped,
                    ..WidgetConfig::default()
                },
                ..ButtonConfig::default()
            },
        );
        map_signal(sig)
    }
}
