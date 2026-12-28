use flowi::{
    Checkbox, CheckboxConfig, CollapsibleHeader, CollapsibleHeaderConfig, Layout, LayoutConfig,
    LayoutDirection, LayoutPadding, LayoutSizing, Menu, MenuConfig, MenuItemConfig, Popup, Slider,
    SliderConfig, TooltipAnchor, TooltipConfig, UiInput, WidgetConfig, fit,
};
use retrovert_ui_service::UiAnchoredPopoverConfig;
use retrovert_ui_service::host::UiWidgetsHost;
use retrovert_ui_service::sys::{
    UiCheckboxResult, UiCollapsibleResult, UiDropdownOptions, UiDropdownResult, UiPopoverConfig,
    UiSliderFloatConfig, UiSliderFloatResult, UiSliderIntConfig, UiSliderIntResult,
    UiTextInputConfig, UiTextInputOptions, UiTextInputResult,
};

use super::{HostHandle, ScopeKind, clamp_px};

pub(crate) struct WidgetsHost {
    state: HostHandle,
}

impl WidgetsHost {
    pub(crate) fn new(state: HostHandle) -> Self {
        Self { state }
    }
}

impl UiWidgetsHost for WidgetsHost {
    fn checkbox(&mut self, label: &str, checked: bool) -> UiCheckboxResult {
        let id = self.state.0.borrow_mut().next_id("chk", label);
        let mut next = checked;
        let sig = Checkbox::new(
            label,
            &mut next,
            CheckboxConfig {
                widget: WidgetConfig {
                    id_override: &id,
                    ..WidgetConfig::default()
                },
                ..CheckboxConfig::default()
            },
        );
        UiCheckboxResult {
            checked: next,
            changed: next != checked,
            hovered: sig.hovered,
            focused: sig.focused,
        }
    }

    unsafe fn text_input(
        &mut self,
        _label: &str,
        _buf: *mut u8,
        _buf_cap: u64,
        initial_len: u64,
        _config: UiTextInputConfig,
    ) -> UiTextInputResult {
        UiTextInputResult {
            len: initial_len,
            ..UiTextInputResult::default()
        }
    }

    unsafe fn text_input_placeholder(
        &mut self,
        _label: &str,
        _placeholder: &str,
        _buf: *mut u8,
        _buf_cap: u64,
        options: UiTextInputOptions,
    ) -> UiTextInputResult {
        UiTextInputResult {
            len: options.initial_len,
            ..UiTextInputResult::default()
        }
    }

    unsafe fn dropdown_bytes(
        &mut self,
        _label: &str,
        _options: *const u8,
        _options_size: u32,
        _options_count: u32,
        args: UiDropdownOptions,
    ) -> UiDropdownResult {
        UiDropdownResult {
            selected_index: args.selected_index.max(0),
            ..UiDropdownResult::default()
        }
    }

    fn find_shortcut_pressed(&mut self) -> bool {
        false
    }

    fn tooltip(&mut self, text: &str) {
        let id = self.state.0.borrow_mut().next_id("tip", text);
        Popup::tooltip(
            id.as_str(),
            text,
            TooltipConfig {
                anchor: TooltipAnchor::Cursor,
                ..TooltipConfig::default()
            },
        );
    }

    fn begin_popover(&mut self, config: UiPopoverConfig) -> bool {
        self.state.0.borrow_mut().scopes.push(ScopeKind::Popover);
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            direction: LayoutDirection::TopToBottom,
            sizing: LayoutSizing {
                width: fit!(),
                height: fit!(),
            },
            padding: LayoutPadding::from(super::clamp_u16(config.padding)),
            child_gap: super::clamp_u16(config.gap),
            ..LayoutConfig::default()
        });
        true
    }

    fn begin_popover_anchored(&mut self, _config: UiAnchoredPopoverConfig<'_>) -> bool {
        self.begin_popover(UiPopoverConfig::default())
    }

    fn end_popover(&mut self) {
        if self.state.0.borrow_mut().pop_matching(ScopeKind::Popover) {
            Layout::end();
        }
    }

    fn open_context_menu(&mut self, id: &str) {
        let scoped = self.state.0.borrow().scoped_id("menu", id);
        Menu::open(scoped.as_str(), UiInput::mouse_window_position());
    }

    fn begin_context_menu(&mut self, id: &str) -> bool {
        let scoped = self.state.0.borrow().scoped_id("menu", id);
        if !Menu::begin(scoped.as_str(), MenuConfig::default()) {
            return false;
        }
        self.state
            .0
            .borrow_mut()
            .scopes
            .push(ScopeKind::ContextMenu);
        true
    }

    fn menu_item(&mut self, label: &str, disabled: bool) -> bool {
        Menu::item(
            label,
            MenuItemConfig {
                disabled,
                ..MenuItemConfig::default()
            },
        )
        .clicked
    }

    fn menu_separator(&mut self) {
        Menu::separator();
    }

    fn end_context_menu(&mut self) {
        if self
            .state
            .0
            .borrow_mut()
            .pop_matching(ScopeKind::ContextMenu)
        {
            Menu::end();
        }
    }

    fn begin_collapsible_header(&mut self, label: &str, expanded: bool) -> UiCollapsibleResult {
        let id = self.state.0.borrow_mut().next_id("hdr", label);
        self.state
            .0
            .borrow_mut()
            .scopes
            .push(ScopeKind::CollapsibleHeader);
        let sig = CollapsibleHeader::new(
            label,
            expanded,
            CollapsibleHeaderConfig {
                widget: WidgetConfig {
                    id_override: &id,
                    ..WidgetConfig::default()
                },
                ..CollapsibleHeaderConfig::default()
            },
        );
        let next = if sig.clicked { !expanded } else { expanded };
        UiCollapsibleResult {
            expanded: next,
            changed: next != expanded,
            hovered: sig.hovered,
            focused: sig.focused,
        }
    }

    fn end_collapsible_header(&mut self) {
        let _ = self
            .state
            .0
            .borrow_mut()
            .pop_matching(ScopeKind::CollapsibleHeader);
    }

    fn begin_submenu(&mut self, _label: &str, _disabled: bool) -> bool {
        false
    }

    fn end_submenu(&mut self) {
        let _ = self.state.0.borrow_mut().pop_matching(ScopeKind::Submenu);
    }

    fn slider_int(
        &mut self,
        label: &str,
        value: i32,
        config: UiSliderIntConfig,
    ) -> UiSliderIntResult {
        let id = self.state.0.borrow_mut().next_id("sli", label);
        let min = config.min;
        let max = config.max.max(min);
        let current = value.clamp(min, max);
        let mut next = current;
        #[allow(clippy::cast_precision_loss)]
        let step = if config.step > 0 {
            config.step as f32
        } else {
            1.0
        };
        let sig = Slider::int(
            label,
            &mut next,
            min,
            max,
            SliderConfig {
                step,
                track_height: clamp_px(config.track_height),
                thumb_size: clamp_px(config.thumb_size),
                widget: WidgetConfig {
                    id_override: &id,
                    ..WidgetConfig::default()
                },
                ..SliderConfig::default()
            },
        );
        next = next.clamp(min, max);
        UiSliderIntResult {
            value: next,
            changed: next != current,
            hovered: sig.hovered,
            focused: sig.focused,
        }
    }

    fn slider_float(
        &mut self,
        label: &str,
        value: f32,
        config: UiSliderFloatConfig,
    ) -> UiSliderFloatResult {
        if !config.min.is_finite() || !config.max.is_finite() {
            return UiSliderFloatResult {
                value,
                changed: false,
                hovered: false,
                focused: false,
            };
        }
        let id = self.state.0.borrow_mut().next_id("slf", label);
        let min = config.min;
        let max = config.max.max(min);
        let current = if value.is_finite() {
            value.clamp(min, max)
        } else {
            min
        };
        let mut next = current;
        let sig = Slider::float(
            label,
            &mut next,
            min,
            max,
            SliderConfig {
                track_height: clamp_px(config.track_height),
                thumb_size: clamp_px(config.thumb_size),
                widget: WidgetConfig {
                    id_override: &id,
                    ..WidgetConfig::default()
                },
                ..SliderConfig::default()
            },
        );
        let clamped = if next.is_finite() {
            next.clamp(min, max)
        } else {
            current
        };
        UiSliderFloatResult {
            value: clamped,
            changed: (clamped - current).abs() > f32::EPSILON,
            hovered: sig.hovered,
            focused: sig.focused,
        }
    }
}
