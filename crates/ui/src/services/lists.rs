use flowi::{
    Layout, LayoutAlignmentY, LayoutChildAlignment, LayoutConfig, LayoutDirection, LayoutSizing,
    ListUniform, ListUniformOpts, Text, TextConfig, fixed, grow,
};
use retrovert_ui_service::host::UiListsHost;
use retrovert_ui_service::sys::{
    UiColumnCell, UiListConfig, UiListHorizontalConfig, UiListHorizontalOpenConfig,
    UiListHorizontalViewport, UiListOpenConfig, UiListRange, UiListRowGutterSignal,
    UiListRowSignal, UiListRowStyle, UiListScrollCommand, UiListScrollKind, UiListViewport,
};

use super::{HostHandle, ScopeKind, clamp_px, unpack_rgba};

pub(crate) struct ListsHost {
    state: HostHandle,
}

impl ListsHost {
    pub(crate) fn new(state: HostHandle) -> Self {
        Self { state }
    }
}

fn begin_uniform_list(
    state: &HostHandle,
    id: &str,
    total: u32,
    config: UiListConfig,
    scroll: UiListScrollCommand,
    horizontal: UiListHorizontalConfig,
) -> UiListRange {
    let scoped = state.0.borrow_mut().next_id("list", id);
    let row_height = if config.row_height.is_finite() && config.row_height > 0.0 {
        config.row_height
    } else {
        24.0
    };
    let gap = clamp_px(config.gap);
    {
        let mut st = state.0.borrow_mut();
        st.scopes.push(ScopeKind::List);
        st.list_row_height_stack.push(row_height);
    }
    if scroll.kind == UiListScrollKind::ScrollToRow as u32 {
        ListUniform::scroll_to_row_align(scoped.as_str(), scroll.row, scroll.align);
    } else if scroll.kind == UiListScrollKind::EnsureVisible as u32 {
        #[allow(clippy::cast_precision_loss)]
        let margin = (row_height + gap) * scroll.margin_rows as f32;
        ListUniform::ensure_visible(scoped.as_str(), scroll.row, margin);
    }
    if horizontal.set_scroll_x && horizontal.scroll_to_x.is_finite() {
        ListUniform::set_scroll_offset_x(scoped.as_str(), horizontal.scroll_to_x.max(0.0));
    }
    let content_width = if horizontal.content_width.is_finite() && horizontal.content_width > 0.0 {
        horizontal.content_width
    } else {
        0.0
    };
    let range = ListUniform::begin(
        scoped.as_str(),
        total,
        ListUniformOpts {
            height_hint: row_height,
            gap,
            no_gap: gap <= 0.0,
            pinned_gutter_width: clamp_px(horizontal.pinned_gutter_width),
            content_width,
            ..ListUniformOpts::default()
        },
    );
    UiListRange {
        start: range.start,
        end: range.end,
        total,
    }
}

impl UiListsHost for ListsHost {
    fn begin_list(&mut self, id: &str, total_count: u32, config: UiListConfig) -> UiListRange {
        begin_uniform_list(
            &self.state,
            id,
            total_count,
            config,
            UiListScrollCommand::default(),
            UiListHorizontalConfig::default(),
        )
    }

    fn begin_list_with_scroll(
        &mut self,
        id: &str,
        total_count: u32,
        open: UiListOpenConfig,
    ) -> UiListViewport {
        let range = begin_uniform_list(
            &self.state,
            id,
            total_count,
            open.config,
            open.scroll,
            UiListHorizontalConfig::default(),
        );
        let info = ListUniform::begin_info();
        #[allow(clippy::cast_possible_truncation)]
        let scroll_offset_y = info.scroll_offset_y as f32;
        UiListViewport {
            start: range.start,
            end: range.end,
            total: range.total,
            scroll_offset_y,
            viewport_height: info.viewport_height,
            first_visible_row: info.first_visible_row,
            visible_row_count: info.visible_row_count,
        }
    }

    fn begin_list_with_horizontal(
        &mut self,
        id: &str,
        total_count: u32,
        open: UiListHorizontalOpenConfig,
    ) -> UiListHorizontalViewport {
        let range = begin_uniform_list(
            &self.state,
            id,
            total_count,
            open.open.config,
            open.open.scroll,
            open.horizontal,
        );
        let info = ListUniform::begin_info();
        #[allow(clippy::cast_possible_truncation)]
        let scroll_offset_y = info.scroll_offset_y as f32;
        let viewport = UiListViewport {
            start: range.start,
            end: range.end,
            total: range.total,
            scroll_offset_y,
            viewport_height: info.viewport_height,
            first_visible_row: info.first_visible_row,
            visible_row_count: info.visible_row_count,
        };
        UiListHorizontalViewport {
            viewport,
            viewport_width: info.body_viewport_width,
            char_width: 0.0,
            scroll_offset_x: info.scroll_offset_x,
        }
    }

    fn end_list(&mut self) {
        let popped = {
            let mut st = self.state.0.borrow_mut();
            let ok = st.pop_matching(ScopeKind::List);
            if ok {
                st.list_row_height_stack.pop();
            }
            ok
        };
        if popped {
            ListUniform::end();
        }
    }

    fn begin_item(&mut self, index: u32, style: UiListRowStyle) -> UiListRowSignal {
        let (selected_bg, row_height) = {
            let mut st = self.state.0.borrow_mut();
            st.scopes.push(ScopeKind::ListItem);
            (
                st.palette.surface_selected,
                st.list_row_height_stack.last().copied().unwrap_or(24.0),
            )
        };
        let bg = if style.bg_rgba != 0 {
            unpack_rgba(style.bg_rgba)
        } else if style.selected {
            unpack_rgba(selected_bg)
        } else {
            flowi::Color::TRANSPARENT
        };
        ListUniform::item_begin(index);
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(clamp_px(row_height).max(1.0)),
            },
            color: bg,
            child_alignment: LayoutChildAlignment {
                x: flowi::LayoutAlignmentX::Left,
                y: LayoutAlignmentY::Center,
            },
            ..LayoutConfig::default()
        });
        UiListRowSignal::default()
    }

    fn begin_item_with_gutter(
        &mut self,
        index: u32,
        style: UiListRowStyle,
    ) -> UiListRowGutterSignal {
        UiListRowGutterSignal {
            row: self.begin_item(index, style),
            gutter_clicked: false,
        }
    }

    fn end_item(&mut self) {
        if self.state.0.borrow_mut().pop_matching(ScopeKind::ListItem) {
            Layout::end();
            ListUniform::item_end();
        }
    }

    fn column_cell(&mut self, cell: UiColumnCell, text: &str) {
        let (font, default_color) = {
            let st = self.state.0.borrow();
            (st.ui_font, st.palette.text_primary)
        };
        let width = if cell.width.is_finite() && cell.width > 0.0 {
            fixed!(cell.width)
        } else {
            grow!()
        };
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            sizing: LayoutSizing {
                width,
                height: grow!(),
            },
            child_alignment: LayoutChildAlignment {
                x: flowi::LayoutAlignmentX::Left,
                y: LayoutAlignmentY::Center,
            },
            ..LayoutConfig::default()
        });
        Text::styled(
            text,
            TextConfig {
                font,
                color: unpack_rgba(if cell.color_rgba == 0 {
                    default_color
                } else {
                    cell.color_rgba
                }),
                ..TextConfig::default()
            },
        );
        Layout::end();
    }

    fn begin_column_cell(&mut self, width: f32) {
        self.state.0.borrow_mut().scopes.push(ScopeKind::ColumnCell);
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: if width.is_finite() && width > 0.0 {
                    fixed!(width)
                } else {
                    grow!()
                },
                height: grow!(),
            },
            ..LayoutConfig::default()
        });
    }

    fn end_column_cell(&mut self) {
        if self
            .state
            .0
            .borrow_mut()
            .pop_matching(ScopeKind::ColumnCell)
        {
            Layout::end();
        }
    }

    fn begin_pinned_gutter(&mut self, bg_rgba: u32) {
        self.state
            .0
            .borrow_mut()
            .scopes
            .push(ScopeKind::PinnedGutter);
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            color: if bg_rgba == 0 {
                flowi::Color::TRANSPARENT
            } else {
                unpack_rgba(bg_rgba)
            },
            ..LayoutConfig::default()
        });
    }

    fn end_pinned_gutter(&mut self) {
        if self
            .state
            .0
            .borrow_mut()
            .pop_matching(ScopeKind::PinnedGutter)
        {
            Layout::end();
        }
    }

    fn begin_scrollable_column_cell(&mut self, _content_origin_x: f64) {
        self.state
            .0
            .borrow_mut()
            .scopes
            .push(ScopeKind::ScrollableColumnCell);
        Layout::start_auto();
        Layout::configure(LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: grow!(),
                height: grow!(),
            },
            ..LayoutConfig::default()
        });
    }

    fn end_scrollable_column_cell(&mut self) {
        if self
            .state
            .0
            .borrow_mut()
            .pop_matching(ScopeKind::ScrollableColumnCell)
        {
            Layout::end();
        }
    }

    fn column_span(&mut self, text: &str, color_rgba: u32) {
        let (font, default_color) = {
            let st = self.state.0.borrow();
            (st.ui_font, st.palette.text_primary)
        };
        Text::styled(
            text,
            TextConfig {
                font,
                color: unpack_rgba(if color_rgba == 0 {
                    default_color
                } else {
                    color_rgba
                }),
                ..TextConfig::default()
            },
        );
    }
}
