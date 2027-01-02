use flowi::{
    Item, ItemFlags, Layout, LayoutConfig, LayoutSizing, LayoutSizingAxis, Painter, PolyPoint,
    PolylineFlags, PolylineStyle, Stroke, UiInput, element_state, fixed,
};
use retrovert_ui_service::host::UiCanvasHost;
use retrovert_ui_service::sys::{
    UiAxisLine, UiCanvasConfig, UiCanvasInput, UiPoint, UiRect, UiRgbaImageDesc, UiStroke,
};

use super::{HostHandle, ScopeKind, clamp_px, unpack_rgba};

pub(crate) struct CanvasHost {
    state: HostHandle,
}

impl CanvasHost {
    pub(crate) fn new(state: HostHandle) -> Self {
        Self { state }
    }
}

fn axis_px(px: f32) -> LayoutSizingAxis {
    if px.is_finite() && px > 0.0 {
        fixed!(px)
    } else {
        LayoutSizingAxis::GROW
    }
}

fn canvas_item_flags(in_scroll_area: bool) -> ItemFlags {
    let base = ItemFlags::CLICKABLE
        | ItemFlags::DOUBLE_CLICK
        | ItemFlags::RIGHT_CLICK
        | ItemFlags::DRAGGABLE;
    if in_scroll_area {
        base
    } else {
        base | ItemFlags::SCROLL_TARGET
    }
}

fn center_hairline_coord(coord: f32) -> f32 {
    if coord >= 0.0 {
        (coord - 0.5).max(0.0)
    } else {
        coord - 0.5
    }
}

impl UiCanvasHost for CanvasHost {
    fn begin_canvas(&mut self, id: &str, config: UiCanvasConfig) -> UiCanvasInput {
        let in_scroll_area = {
            let mut st = self.state.0.borrow_mut();
            let in_scroll = st.scopes.contains(&ScopeKind::ScrollArea);
            st.scopes.push(ScopeKind::Canvas);
            in_scroll
        };
        let interactive = !id.is_empty();
        let scoped = if interactive {
            Some(self.state.0.borrow_mut().next_id("canvas", id))
        } else {
            None
        };
        if let Some(ref scoped_id) = scoped {
            Layout::start(scoped_id.as_str());
        } else {
            Layout::start_auto();
        }
        Layout::configure(LayoutConfig {
            sizing: LayoutSizing {
                width: axis_px(config.width),
                height: axis_px(config.height),
            },
            color: if config.bg_rgba == 0 {
                flowi::Color::TRANSPARENT
            } else {
                unpack_rgba(config.bg_rgba)
            },
            ..LayoutConfig::default()
        });

        let mut out = UiCanvasInput {
            width: clamp_px(config.width),
            height: clamp_px(config.height),
            modifiers: UiInput::keyboard_modifiers().bits() & 0x0f,
            ..UiCanvasInput::default()
        };
        if let Some(ref scoped_id) = scoped {
            // `UiInput::get_element_state` returns raw physical px, while `Painter` scales
            // logical px by `ui_scale`; `flowi::element_state` normalises to logical px.
            let elem = element_state(scoped_id.as_str());
            if elem.found {
                out.width = elem.size.x;
                out.height = elem.size.y;
            }
            let cursor = UiInput::mouse_position(scoped_id.as_str());
            out.cursor_x = cursor.x;
            out.cursor_y = cursor.y;
            let wheel = UiInput::mouse_wheel_delta(scoped_id.as_str());
            out.wheel_dx = wheel.x;
            out.wheel_dy = wheel.y;
            let state = Item::behavior(scoped_id.as_str(), canvas_item_flags(in_scroll_area));
            out.hovered = state.hovered;
            out.clicked = state.clicked;
            out.right_clicked = state.right_clicked;
            out.double_clicked = state.double_clicked;
        }
        out
    }

    fn end_canvas(&mut self) {
        if self.state.0.borrow_mut().pop_matching(ScopeKind::Canvas) {
            Layout::end();
        }
    }

    fn fill_rect(&mut self, rect: UiRect, color_rgba: u32) {
        Painter::rect(rect.x, rect.y, rect.w, rect.h, unpack_rgba(color_rgba));
    }

    fn stroke_rect(&mut self, rect: UiRect, stroke: UiStroke) {
        Painter::rect_stroke(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            Stroke::new(clamp_px(stroke.width), unpack_rgba(stroke.color_rgba)),
        );
    }

    fn hline(&mut self, line: UiAxisLine) {
        // `flowi::Painter::hline` snaps the rect's top edge to whole device pixels; shifting by
        // half a logical pixel centers the hairline on `line.y` to match `Painter::polyline`.
        Painter::hline(
            line.x,
            center_hairline_coord(line.y),
            line.length,
            unpack_rgba(line.color_rgba),
        );
    }

    fn vline(&mut self, line: UiAxisLine) {
        // `flowi::Painter::vline` snaps the rect's left edge to whole device pixels; shifting by
        // half a logical pixel centers the hairline on `line.x`.
        Painter::vline(
            center_hairline_coord(line.x),
            line.y,
            line.length,
            unpack_rgba(line.color_rgba),
        );
    }

    unsafe fn polyline(&mut self, points: *const UiPoint, points_size: u32, stroke: UiStroke) {
        if points.is_null() || points_size < 2 || !points.is_aligned() {
            return;
        }
        // SAFETY: caller guarantees `points` points to `points_size` initialized `UiPoint` items.
        let slice = unsafe { std::slice::from_raw_parts(points, points_size as usize) };
        let pts: Vec<PolyPoint> = slice
            .iter()
            .map(|p| PolyPoint {
                x: p.x,
                y: p.y,
                intensity: 1.0,
            })
            .collect();
        Painter::polyline(
            &pts,
            PolylineStyle {
                stroke: Stroke::new(
                    clamp_px(stroke.width).max(1.0),
                    unpack_rgba(stroke.color_rgba),
                ),
                flags: PolylineFlags::empty(),
                fill_color: flowi::Color::TRANSPARENT,
                baseline_y: 0.0,
            },
        );
    }

    unsafe fn blit_rgba(&mut self, _desc: UiRgbaImageDesc, _pixels: *const u8, _pixels_size: u32) {}

    unsafe fn blit_rgba_at(
        &mut self,
        _desc: UiRgbaImageDesc,
        _offset_x: f32,
        _offset_y: f32,
        _pixels: *const u8,
        _pixels_size: u32,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn center_hairline_coord_centers_on_axis_without_clamping_offscreen_negative() {
        assert!((center_hairline_coord(0.0) - 0.0).abs() < f32::EPSILON);
        assert!((center_hairline_coord(0.25) - 0.0).abs() < f32::EPSILON);
        assert!((center_hairline_coord(223.5) - 223.0).abs() < f32::EPSILON);
        assert!((center_hairline_coord(-20.0) - (-20.5)).abs() < f32::EPSILON);
    }

    #[test]
    fn canvas_item_flags_omits_scroll_target_inside_scroll_area() {
        assert!(canvas_item_flags(false).contains(ItemFlags::SCROLL_TARGET));
        assert!(!canvas_item_flags(true).contains(ItemFlags::SCROLL_TARGET));
        assert!(canvas_item_flags(true).contains(ItemFlags::CLICKABLE));
    }
}
