mod abi;

pub use abi::canvas::*;
pub use abi::core::*;
pub use abi::lists::*;
pub use abi::widgets::*;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::{
        RawStr, UiContainerConfig, UiFilePickerResult, UiOverlayDrawerConfig, UiPalette,
        UiPanelConfig, UiScrollAreaConfig, UiSignal, UiTextConfig,
    };

    struct StubCoreHost;

    impl UiCoreHost for StubCoreHost {
        fn text(&mut self, _text: &str) {}
        fn text_colored(&mut self, _text: &str, _color_rgba: u32) {}
        fn text_styled(&mut self, _text: &str, _config: UiTextConfig) {}
        fn text_mono_colored(&mut self, _text: &str, _color_rgba: u32) {}
        fn button(&mut self, _label: &str) -> UiSignal {
            panic!("boom");
        }
        fn button_toggle(&mut self, _label: &str, _selected: bool) -> UiSignal {
            UiSignal::default()
        }
        fn begin_row(&mut self, _config: UiContainerConfig) {}
        fn end_row(&mut self) {}
        fn begin_column(&mut self, _config: UiContainerConfig) {}
        fn end_column(&mut self) {}
        fn begin_panel(&mut self, _config: UiPanelConfig) {}
        fn end_panel(&mut self) {}
        fn begin_scroll_area(&mut self, _config: UiScrollAreaConfig) {}
        fn end_scroll_area(&mut self) {}
        fn begin_overlay_drawer(&mut self, _config: UiOverlayDrawerConfig) {}
        fn end_overlay_drawer(&mut self) {}
        fn spacer(&mut self) {}
        fn flex_spacer(&mut self) {}
        fn separator(&mut self) {}
        fn palette(&mut self) -> UiPalette {
            crate::DARK_PALETTE
        }
        fn content_width(&mut self) -> f32 {
            640.0
        }
        fn set_clipboard_text(&mut self, text: &str) -> bool {
            !text.is_empty() && !text.contains('\0')
        }
        fn key_modifiers(&mut self) -> u32 {
            0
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
        fn push_id(&mut self, _id: &str) {}
        fn push_id_index(&mut self, _id: &str, _index: u32) {}
        fn pop_id(&mut self) {}
        fn button_named(&mut self, _id: &str, _label: &str) -> UiSignal {
            UiSignal::default()
        }
        fn button_toggle_named(&mut self, _id: &str, _label: &str, _selected: bool) -> UiSignal {
            UiSignal::default()
        }
    }

    struct RecordingPolicy {
        panics: Vec<&'static str>,
    }

    impl UiCorePolicy for RecordingPolicy {
        fn allow_call(&mut self, _slot: &'static str) -> bool {
            true
        }

        fn on_panic(&mut self, slot: &'static str) {
            self.panics.push(slot);
        }
    }

    #[test]
    fn adapter_traps_panics_and_serves_palette() {
        let mut adapter = UiCoreAdapter::new(StubCoreHost, RecordingPolicy { panics: Vec::new() });
        // SAFETY: `adapter` stays live and pinned for the closure on the current thread.
        unsafe {
            adapter.with_vtable(|vt| {
                let sig = (vt.button)(vt.ctx, RawStr::borrow("play"));
                assert!(!sig.clicked);
                assert_eq!((vt.palette)(vt.ctx).accent, crate::DARK_PALETTE.accent);
                assert!(((vt.content_width)(vt.ctx) - 640.0).abs() < f32::EPSILON);
            });
        }
        assert_eq!(adapter.policy.panics, vec!["button"]);
    }
}
