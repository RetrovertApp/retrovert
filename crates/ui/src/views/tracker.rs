//! Classic tracker pattern view with channel-aligned voice scopes.
//!
//! Renders a scrollable pattern grid (row numbers, per-channel note/instrument/
//! volume/effect columns, beat dividers, active-row highlight and auto-centering)
//! beneath a lockstep-aligned horizontal row of voice scopes.

use std::fmt::Write as _;

use flowi::{
    BorderWidthConfig, Color, CornerRadius, Item, ItemFlags, Key, KeyModifier, LayoutAlignmentX,
    LayoutAlignmentY, LayoutBorder, LayoutChildAlignment, LayoutConfig, LayoutDirection,
    LayoutPadding, LayoutSizing, Painter, Text, TextSpan, TextStyle, UiInput, element_state,
    fixed, grow,
};
use retrovert_present::{CellClass, GridCell, GridColumn, PatternGrid};

use crate::font::UiFonts;
use crate::model::UiSnapshot;
use crate::theme::Palette;
use crate::views::scopes_plugin::ChannelStripSpec;
use crate::views::{
    PillStyle, clickable_pill, container, container_auto, spacer_grow, text_tracked, text_ui,
    toggle_pill_colors,
};

const GUTTER_WIDTH: f32 = 36.0;
const WIDE_CHANNEL_GAP: f32 = 4.0;
const TIGHT_CHANNEL_GAP: f32 = 2.0;
const SCOPE_STRIP_HEIGHT: f32 = 96.0;
const HEADER_BAR_HEIGHT: f32 = 34.0;
const COLUMN_HEADER_HEIGHT: f32 = 24.0;
const ROW_HEIGHT: f32 = 20.0;
const HSCROLL_HEIGHT: f32 = 16.0;
const WIDE_CHANNEL_PAD_X: f32 = 6.0;
const TIGHT_CHANNEL_PAD_X: f32 = 3.0;
const TIGHT_CHANNEL_THRESHOLD: f32 = 96.0;
const MIN_CHANNEL_WIDTH: f32 = 32.0;
const MIN_SCOPE_ONLY_WIDTH: f32 = 36.0;
const MAX_CHANNEL_WIDTH: f32 = 340.0;
const FALLBACK_CHAR_WIDTH: f32 = 7.5;
const FALLBACK_GRID_WIDTH: f32 = 1280.0;
const FALLBACK_GRID_HEIGHT: f32 = 520.0;
const MONO_FONT_SIZE: f32 = 12.0;
const HEADER_FONT_SIZE: f32 = 10.5;

const COLOR_VOLUME: Color = Color::rgb(74, 222, 128);
const COLOR_EFFECT: Color = Color::rgb(167, 139, 250);

/// Computed horizontal geometry for the tracker grid and its aligned scope strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChannelLayout {
    /// Width of each channel column in logical pixels.
    pub channel_width: f32,
    /// Horizontal gap between adjacent channel columns in logical pixels.
    pub channel_gap: f32,
    /// Horizontal inner padding inside each pattern channel column in logical pixels.
    pub channel_pad_x: f32,
    /// Number of channels that fit across the viewport.
    pub visible_channels: usize,
    /// Clamped first visible channel index.
    pub first_channel: usize,
    /// Total channel count.
    pub total_channels: usize,
    /// Number of leading pattern columns that fit inside `channel_width`.
    pub fitting_columns: usize,
}

impl ChannelLayout {
    /// Converts this tracker channel geometry into the matching [`ChannelStripSpec`]
    /// so [`crate::views::scopes_plugin::ScopesPluginView`] aligns pixel-for-pixel.
    #[must_use]
    pub const fn to_scope_strip(self) -> ChannelStripSpec {
        ChannelStripSpec {
            gutter_width: GUTTER_WIDTH,
            channel_width: self.channel_width,
            channel_gap: self.channel_gap,
            first_channel: self.first_channel,
            visible_channels: self.visible_channels,
            total_channels: self.total_channels,
            strip_height: SCOPE_STRIP_HEIGHT,
        }
    }

    /// Left X coordinate of visible slot `slot_index` (`0..visible_channels`) inside the grid.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn slot_x(self, slot_index: usize) -> f32 {
        GUTTER_WIDTH + self.channel_gap + slot_index as f32 * (self.channel_width + self.channel_gap)
    }

    /// Maximum valid `first_channel` offset.
    #[must_use]
    pub const fn max_first_channel(self) -> usize {
        self.total_channels.saturating_sub(self.visible_channels)
    }
}

/// Read-only view of the pattern state passed into [`TrackerView::draw`].
pub struct TrackerData<'a> {
    /// Active pattern grid (may be empty if idle or non-tracker format).
    pub grid: &'a PatternGrid,
    /// Pattern channel display names from the decoder layout.
    pub channel_names: &'a [String],
    /// Pattern column header labels from the decoder layout.
    pub column_labels: &'a [String],
    /// Scope channel count (used when a non-tracker format has scopes but no pattern cells).
    pub scope_channel_count: usize,
    /// Current playing row (updates every frame even when pattern cells are unchanged).
    pub cursor: u32,
}

/// Stateful tracker panel view owning horizontal/vertical scroll state and reusable draw buffers.
pub struct TrackerView {
    first_channel: usize,
    follow_playback: bool,
    manual_top_row: i64,
    last_track_rev: u64,
    scratch_text: String,
    scratch_spans: Vec<TextSpan>,
}

impl Default for TrackerView {
    fn default() -> Self {
        Self::new()
    }
}

impl TrackerView {
    /// Creates a new tracker view starting at channel 0 with playback auto-follow enabled.
    #[must_use]
    pub fn new() -> Self {
        Self {
            first_channel: 0,
            follow_playback: true,
            manual_top_row: 0,
            last_track_rev: 0,
            scratch_text: String::with_capacity(64),
            scratch_spans: Vec::with_capacity(16),
        }
    }

    /// Resets scroll state when a new track mounts.
    pub fn sync_track_rev(&mut self, track_rev: u64) {
        if self.last_track_rev != track_rev {
            self.last_track_rev = track_rev;
            self.first_channel = 0;
            self.follow_playback = true;
            self.manual_top_row = 0;
        }
    }

    /// Draws the tracker panel: top status strip, channel-aligned scopes, and pattern grid.
    #[allow(clippy::too_many_lines)]
    pub fn draw(
        &mut self,
        snap: &UiSnapshot,
        data: &TrackerData<'_>,
        p: &Palette,
        fonts: &UiFonts,
        draw_scopes: impl FnOnce(ChannelStripSpec),
    ) {
        let total_channels = if data.grid.channels() > 0 {
            data.grid.channels()
        } else {
            data.scope_channel_count
        };

        let mono_style = TextStyle {
            font_id: fonts.mono.map_or(0, |f| f.0),
            font_size: MONO_FONT_SIZE,
            letter_spacing: 0.0,
            tab_width: 0.0,
        };
        let char_w = measure_char_width(mono_style);

        // Measure the grid width from the previous frame (or viewport fallback on frame 0)
        // so both the scope strip and the pattern grid use identical column widths.
        let prev_grid = element_state("tracker_grid");
        let viewport_w = UiInput::viewport_size().x;
        let avail_w = if prev_grid.found && prev_grid.size.x > 64.0 {
            prev_grid.size.x
        } else if viewport_w > 64.0 {
            (viewport_w - 16.0).max(MIN_CHANNEL_WIDTH + GUTTER_WIDTH + TIGHT_CHANNEL_GAP)
        } else {
            FALLBACK_GRID_WIDTH
        };

        let layout = compute_channel_layout(
            avail_w,
            total_channels,
            data.grid.columns(),
            char_w,
            self.first_channel,
        );
        self.first_channel = layout.first_channel;

        let mut step_channels: isize = 0;
        let mut toggle_follow = false;

        container_auto(
            LayoutConfig {
                direction: LayoutDirection::TopToBottom,
                sizing: LayoutSizing {
                    width: grow!(),
                    height: grow!(),
                },
                padding: LayoutPadding::from(8),
                child_gap: 6,
                color: p.canvas,
                ..LayoutConfig::default()
            },
            || {
                draw_tracker_header(
                    snap,
                    data,
                    layout,
                    self.follow_playback,
                    p,
                    fonts,
                    &mut step_channels,
                    &mut toggle_follow,
                );

                if total_channels > 0 {
                    draw_scopes(layout.to_scope_strip());
                }

                if data.grid.channels() > 0 {
                    self.draw_pattern_grid(data, layout, mono_style, char_w, p, fonts);
                } else {
                    draw_empty_tracker_state(snap, data.scope_channel_count > 0, p, fonts);
                }

                if layout.total_channels > layout.visible_channels {
                    draw_horizontal_scrollbar(
                        layout,
                        p,
                        &mut self.first_channel,
                    );
                }
            },
        );

        if toggle_follow {
            let visible_rows = visible_row_count(if prev_grid.found && prev_grid.size.y > 1.0 {
                prev_grid.size.y
            } else {
                FALLBACK_GRID_HEIGHT
            });
            self.toggle_follow(data.cursor, data.grid.window_lo(), data.grid.rows(), visible_rows);
        }
        if step_channels != 0 {
            self.scroll_channels_by(step_channels, layout.max_first_channel());
        }
    }

    fn toggle_follow(&mut self, cursor: u32, window_lo: u32, rows: usize, visible_rows: usize) {
        if self.follow_playback {
            self.manual_top_row = clamp_manual_top_row(
                centered_top_row(cursor, visible_rows),
                window_lo,
                rows,
                visible_rows,
            );
            self.follow_playback = false;
        } else {
            self.follow_playback = true;
        }
    }

    fn scroll_channels_by(&mut self, delta: isize, max_first: usize) {
        let next = self.first_channel.saturating_add_signed(delta);
        self.first_channel = next.min(max_first);
    }

    fn draw_pattern_grid(
        &mut self,
        data: &TrackerData<'_>,
        layout: ChannelLayout,
        mono_style: TextStyle,
        char_w: f32,
        p: &Palette,
        fonts: &UiFonts,
    ) {
        let header_style = TextStyle {
            font_id: fonts.mono.map_or(0, |f| f.0),
            font_size: HEADER_FONT_SIZE,
            letter_spacing: 0.5,
            tab_width: 0.0,
        };

        container(
            "tracker_grid",
            LayoutConfig {
                sizing: LayoutSizing {
                    width: grow!(),
                    height: grow!(),
                },
                color: p.card,
                radius: CornerRadius::uniform(8.0),
                border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
                ..LayoutConfig::default()
            },
            || {
                let _sig = Item::behavior(
                    "tracker_grid",
                    ItemFlags::CLICKABLE | ItemFlags::SCROLL_TARGET,
                );
                let st = element_state("tracker_grid");
                let grid_w = if st.found && st.size.x > 1.0 {
                    st.size.x
                } else {
                    FALLBACK_GRID_WIDTH
                };
                let grid_h = if st.found && st.size.y > 1.0 {
                    st.size.y
                } else {
                    FALLBACK_GRID_HEIGHT
                };

                self.handle_grid_input(data, layout, grid_h);
                self.draw_column_headers(data, layout, grid_w, grid_h, header_style, p);
                self.draw_pattern_rows(data, layout, grid_w, grid_h, mono_style, char_w, p);
            },
        );
    }

    fn handle_grid_input(
        &mut self,
        data: &TrackerData<'_>,
        layout: ChannelLayout,
        grid_h: f32,
    ) {
        let wheel = UiInput::mouse_wheel_delta("tracker_grid");
        let mods = UiInput::keyboard_modifiers();
        let shift = mods.contains(KeyModifier::SHIFT);
        if wheel.x.abs() > 0.01 {
            let step = if wheel.x > 0.0 { -1 } else { 1 };
            self.scroll_channels_by(step, layout.max_first_channel());
        } else if shift && wheel.y.abs() > 0.01 {
            let step = if wheel.y > 0.0 { -1 } else { 1 };
            self.scroll_channels_by(step, layout.max_first_channel());
        } else if wheel.y.abs() > 0.01 {
            let delta = if wheel.y > 0.0 { -3 } else { 3 };
            let visible_rows = visible_row_count(grid_h);
            if self.follow_playback {
                self.manual_top_row =
                    centered_top_row(data.cursor, visible_rows).saturating_add(delta);
                self.follow_playback = false;
            } else {
                self.manual_top_row = self.manual_top_row.saturating_add(delta);
            }
            self.manual_top_row = clamp_manual_top_row(
                self.manual_top_row,
                data.grid.window_lo(),
                data.grid.rows(),
                visible_rows,
            );
        }

        if !UiInput::text_input_active() {
            if UiInput::key_pressed(Key::Left) {
                self.scroll_channels_by(-1, layout.max_first_channel());
            } else if UiInput::key_pressed(Key::Right) {
                self.scroll_channels_by(1, layout.max_first_channel());
            }
        }
    }

    fn draw_column_headers(
        &mut self,
        data: &TrackerData<'_>,
        layout: ChannelLayout,
        grid_w: f32,
        grid_h: f32,
        header_style: TextStyle,
        p: &Palette,
    ) {
        Painter::rect(0.0, 0.0, grid_w, COLUMN_HEADER_HEIGHT, p.topbar);
        Painter::hline(0.0, COLUMN_HEADER_HEIGHT, grid_w, p.border_subtle);
        Painter::vline(GUTTER_WIDTH, 0.0, grid_h, p.border_subtle);

        let header_text_y = (COLUMN_HEADER_HEIGHT - HEADER_FONT_SIZE) * 0.5;
        Painter::text_styled(6.0, header_text_y, "ROW", header_style, p.text_muted);

        for slot in 0..layout.visible_channels {
            let ch_idx = layout.first_channel + slot;
            if ch_idx >= layout.total_channels {
                break;
            }
            let slot_x = layout.slot_x(slot);
            if slot > 0 {
                Painter::vline(
                    slot_x - layout.channel_gap * 0.5,
                    0.0,
                    grid_h,
                    p.border_subtle,
                );
            }
            self.scratch_text.clear();
            format_column_header(
                ch_idx,
                data.channel_names.get(ch_idx).map(String::as_str),
                data.grid.columns(),
                data.column_labels,
                layout.fitting_columns,
                &mut self.scratch_text,
            );
            Painter::text_styled(
                slot_x + layout.channel_pad_x,
                header_text_y,
                &self.scratch_text,
                header_style,
                p.text_secondary,
            );
        }
    }

    #[allow(clippy::too_many_arguments, clippy::cast_precision_loss)]
    fn draw_pattern_rows(
        &mut self,
        data: &TrackerData<'_>,
        layout: ChannelLayout,
        grid_w: f32,
        grid_h: f32,
        mono_style: TextStyle,
        char_w: f32,
        p: &Palette,
    ) {
        let visible_rows = visible_row_count(grid_h);
        let top_row = if self.follow_playback {
            centered_top_row(data.cursor, visible_rows)
        } else {
            clamp_manual_top_row(
                self.manual_top_row,
                data.grid.window_lo(),
                data.grid.rows(),
                visible_rows,
            )
        };

        let cols_per_ch = data.grid.columns().len();
        let beat_tint = Color::rgba(255, 255, 255, 8);
        let bar_tint = Color::rgba(255, 255, 255, 16);
        let row_text_offset_y = (ROW_HEIGHT - MONO_FONT_SIZE) * 0.5;
        let use_three_digits = data.grid.window_hi().saturating_sub(1) > 0xFF;

        for line in 0..visible_rows {
            let row_y = COLUMN_HEADER_HEIGHT + line as f32 * ROW_HEIGHT;
            if row_y >= grid_h {
                break;
            }
            let signed_row = top_row + i64::try_from(line).unwrap_or(0);
            let Ok(row_idx) = u32::try_from(signed_row) else {
                continue;
            };
            let Some(row_cells) = data.grid.row(row_idx) else {
                continue;
            };

            let is_active = row_idx == data.cursor;
            if is_active {
                Painter::rect(0.0, row_y, grid_w, ROW_HEIGHT, p.row_active);
                Painter::hline(0.0, row_y, grid_w, p.accent);
                Painter::hline(0.0, row_y + ROW_HEIGHT - 1.0, grid_w, p.accent);
            } else if row_idx % 16 == 0 {
                Painter::rect(0.0, row_y, grid_w, ROW_HEIGHT, bar_tint);
            } else if row_idx % 4 == 0 {
                Painter::rect(0.0, row_y, grid_w, ROW_HEIGHT, beat_tint);
            }

            self.scratch_text.clear();
            if use_three_digits {
                let _ = write!(self.scratch_text, "{row_idx:03X}");
            } else {
                let _ = write!(self.scratch_text, "{row_idx:02X}");
            }
            let row_num_color = if is_active {
                p.accent
            } else if row_idx % 4 == 0 {
                p.text_secondary
            } else {
                p.text_muted
            };
            let gutter_text_x = if use_three_digits {
                (GUTTER_WIDTH - char_w * 3.0) * 0.5
            } else {
                (GUTTER_WIDTH - char_w * 2.0) * 0.5
            };
            Painter::text_styled(
                gutter_text_x.max(4.0),
                row_y + row_text_offset_y,
                &self.scratch_text,
                mono_style,
                row_num_color,
            );

            for slot in 0..layout.visible_channels {
                let ch_idx = layout.first_channel + slot;
                if ch_idx >= layout.total_channels {
                    break;
                }
                let start = ch_idx * cols_per_ch;
                let end = start + cols_per_ch;
                let Some(ch_cells) = row_cells.get(start..end) else {
                    continue;
                };
                format_channel_row(
                    ch_cells,
                    data.grid.columns(),
                    layout.fitting_columns,
                    p,
                    is_active,
                    &mut self.scratch_text,
                    &mut self.scratch_spans,
                );
                let cell_x = layout.slot_x(slot) + layout.channel_pad_x;
                Painter::text_spans(
                    cell_x,
                    row_y + row_text_offset_y,
                    &self.scratch_text,
                    mono_style,
                    &self.scratch_spans,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_tracker_header(
    snap: &UiSnapshot,
    data: &TrackerData<'_>,
    layout: ChannelLayout,
    follow_playback: bool,
    p: &Palette,
    fonts: &UiFonts,
    step_channels: &mut isize,
    toggle_follow: &mut bool,
) {
    container_auto(
        LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(HEADER_BAR_HEIGHT),
            },
            padding: LayoutPadding {
                left: 12,
                right: 12,
                top: 0,
                bottom: 0,
            },
            child_gap: 12,
            child_alignment: LayoutChildAlignment {
                x: LayoutAlignmentX::Left,
                y: LayoutAlignmentY::Center,
            },
            color: p.card,
            radius: CornerRadius::uniform(6.0),
            border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
            ..LayoutConfig::default()
        },
        || {
            text_tracked("TRACKER", fonts.mono, 11, p.accent, 1);

            if let Some(track) = snap.active_track() {
                text_ui(&track.title, fonts.ui, 12, p.text_primary);
            }

            let pos = format_tracker_position(
                snap.order,
                snap.pattern,
                if data.grid.rows() > 0 {
                    data.cursor
                } else {
                    snap.row
                },
                data.grid.window_lo(),
                data.grid.rows(),
                data.grid.row_capacity(),
            );
            text_ui(&pos, fonts.mono, 11, p.text_secondary);

            spacer_grow();

            if layout.total_channels > 0 {
                let first_one = layout.first_channel + 1;
                let last_one = (layout.first_channel + layout.visible_channels)
                    .min(layout.total_channels);
                let ch_label = format!("CH {first_one}-{last_one} / {}", layout.total_channels);
                text_ui(&ch_label, fonts.mono, 10, p.text_muted);

                if layout.total_channels > layout.visible_channels {
                    let nav_style = PillStyle {
                        font: fonts.mono,
                        font_size: 11,
                        bg: p.card_elevated,
                        border: p.border_subtle,
                        text_color: p.text_secondary,
                        pad_h: 7,
                        pad_v: 3,
                        radius: 4.0,
                    };
                    if clickable_pill("tracker_ch_prev", "<", nav_style) {
                        *step_channels -= 1;
                    }
                    if clickable_pill("tracker_ch_next", ">", nav_style) {
                        *step_channels += 1;
                    }
                }
            }

            let (bg, border, fg) = toggle_pill_colors(
                follow_playback,
                p,
                p.card_elevated,
                p.border_subtle,
                p.text_secondary,
            );
            if clickable_pill(
                "tracker_follow",
                "FOLLOW",
                PillStyle {
                    font: fonts.mono,
                    font_size: 10,
                    bg,
                    border,
                    text_color: fg,
                    pad_h: 8,
                    pad_v: 4,
                    radius: 4.0,
                },
            ) {
                *toggle_follow = true;
            }
        },
    );
}

fn draw_empty_tracker_state(
    snap: &UiSnapshot,
    has_scopes: bool,
    p: &Palette,
    fonts: &UiFonts,
) {
    container_auto(
        LayoutConfig {
            direction: LayoutDirection::TopToBottom,
            sizing: LayoutSizing {
                width: grow!(),
                height: grow!(),
            },
            child_gap: 6,
            child_alignment: LayoutChildAlignment::CENTER,
            color: p.card,
            radius: CornerRadius::uniform(8.0),
            border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
            ..LayoutConfig::default()
        },
        || {
            let (title, body) = if snap.active_track().is_none() {
                (
                    "NO PATTERN LOADED",
                    "Open a tracker module (.MOD, .XM, .IT, .S3M) to view live pattern rows and channel scopes.",
                )
            } else if has_scopes {
                (
                    "NO SYNCHRONIZED PATTERN VIEW",
                    "This decoder exposes voice scopes above, but does not provide a synchronized pattern grid.",
                )
            } else {
                (
                    "WAITING FOR PATTERN DATA",
                    "Pattern rows will appear here once playback starts.",
                )
            };
            text_tracked(title, fonts.mono, 12, p.text_secondary, 1);
            text_ui(body, fonts.ui, 12, p.text_muted);
        },
    );
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn draw_horizontal_scrollbar(
    layout: ChannelLayout,
    p: &Palette,
    first_channel: &mut usize,
) {
    container(
        "tracker_hscroll",
        LayoutConfig {
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(HSCROLL_HEIGHT),
            },
            color: p.card,
            radius: CornerRadius::uniform(4.0),
            border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
            ..LayoutConfig::default()
        },
        || {
            let sig = Item::behavior(
                "tracker_hscroll",
                ItemFlags::CLICKABLE | ItemFlags::DRAGGABLE,
            );
            let st = element_state("tracker_hscroll");
            let w = if st.found && st.size.x > 1.0 {
                st.size.x
            } else {
                FALLBACK_GRID_WIDTH
            };
            let h = if st.found && st.size.y > 1.0 {
                st.size.y
            } else {
                HSCROLL_HEIGHT
            };

            let total = layout.total_channels.max(1) as f32;
            let visible = layout.visible_channels.max(1) as f32;
            let max_first = layout.max_first_channel();
            let thumb_w = ((visible / total) * (w - 4.0)).clamp(32.0, (w - 4.0).max(32.0));
            let track_span = (w - 4.0 - thumb_w).max(0.0);
            let ratio = if max_first > 0 {
                *first_channel as f32 / max_first as f32
            } else {
                0.0
            };
            let thumb_x = 2.0 + ratio * track_span;
            Painter::rect_rounded(thumb_x, 3.0, thumb_w, (h - 6.0).max(4.0), 3.0, p.accent);

            if (sig.clicked || st.active) && st.found && st.size.x > 1.0 && max_first > 0 {
                let mouse = UiInput::mouse_position("tracker_hscroll");
                let centered = (mouse.x - 2.0 - thumb_w * 0.5).clamp(0.0, track_span.max(1.0));
                let next_ratio = if track_span > 0.0 {
                    (centered / track_span).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                *first_channel = ((next_ratio * max_first as f32).round() as usize).min(max_first);
            }
        },
    );
}

fn measure_char_width(style: TextStyle) -> f32 {
    let m = Text::measure("M", style);
    if m.width.is_finite() && m.width > 1.0 {
        m.width
    } else {
        FALLBACK_CHAR_WIDTH
    }
}

/// Computes column widths, visible channel count, and clamped horizontal offset.
///
/// Adapts tightly to the available horizontal space so all channels fit on screen
/// whenever each channel can hold at least its leading column (shrinking gaps,
/// padding, and trailing columns before falling back to horizontal scrolling).
#[must_use]
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn compute_channel_layout(
    avail_w: f32,
    total_channels: usize,
    columns: &[GridColumn],
    char_w: f32,
    first_channel: usize,
) -> ChannelLayout {
    let char_w = if char_w.is_finite() && char_w > 1.0 {
        char_w
    } else {
        FALLBACK_CHAR_WIDTH
    };
    if total_channels == 0 {
        return ChannelLayout {
            channel_width: MIN_CHANNEL_WIDTH,
            channel_gap: WIDE_CHANNEL_GAP,
            channel_pad_x: WIDE_CHANNEL_PAD_X,
            visible_channels: 0,
            first_channel: 0,
            total_channels: 0,
            fitting_columns: 0,
        };
    }

    let min_channel_w_tight = if let Some(first) = columns.first() {
        (f32::from(first.width) * char_w + TIGHT_CHANNEL_PAD_X * 2.0)
            .clamp(MIN_CHANNEL_WIDTH, MAX_CHANNEL_WIDTH)
    } else {
        MIN_SCOPE_ONLY_WIDTH
    };
    let min_channel_w_wide = if let Some(first) = columns.first() {
        (f32::from(first.width) * char_w + WIDE_CHANNEL_PAD_X * 2.0)
            .clamp(MIN_CHANNEL_WIDTH, MAX_CHANNEL_WIDTH)
    } else {
        MIN_SCOPE_ONLY_WIDTH
    };

    let gaps_count = total_channels.saturating_sub(1) as f32;
    let usable_wide = (avail_w - GUTTER_WIDTH - WIDE_CHANNEL_GAP).max(min_channel_w_wide);
    let per_ch_wide = (usable_wide - gaps_count * WIDE_CHANNEL_GAP) / total_channels as f32;

    let usable_tight = (avail_w - GUTTER_WIDTH - TIGHT_CHANNEL_GAP).max(min_channel_w_tight);
    let per_ch_tight = (usable_tight - gaps_count * TIGHT_CHANNEL_GAP) / total_channels as f32;

    let fit_for = |width: f32, pad_x: f32| {
        let inner_chars = ((width - pad_x * 2.0).max(char_w) / char_w).floor() as usize;
        columns_fitting(columns, inner_chars)
    };

    let wide_w = per_ch_wide.min(MAX_CHANNEL_WIDTH).floor();
    let tight_w = per_ch_tight.min(MAX_CHANNEL_WIDTH).floor();
    let use_wide = per_ch_wide >= TIGHT_CHANNEL_THRESHOLD
        && per_ch_wide >= min_channel_w_wide
        && fit_for(wide_w, WIDE_CHANNEL_PAD_X) >= fit_for(tight_w, TIGHT_CHANNEL_PAD_X);

    let (channel_width, channel_gap, channel_pad_x, visible_channels) = if use_wide {
        (wide_w, WIDE_CHANNEL_GAP, WIDE_CHANNEL_PAD_X, total_channels)
    } else if per_ch_tight >= min_channel_w_tight {
        (
            tight_w,
            TIGHT_CHANNEL_GAP,
            TIGHT_CHANNEL_PAD_X,
            total_channels,
        )
    } else {
        let step = min_channel_w_tight + TIGHT_CHANNEL_GAP;
        let visible = (((usable_tight + TIGHT_CHANNEL_GAP) / step).floor() as usize)
            .max(1)
            .min(total_channels);
        let filled = ((usable_tight - visible.saturating_sub(1) as f32 * TIGHT_CHANNEL_GAP)
            / visible as f32)
            .clamp(min_channel_w_tight, MAX_CHANNEL_WIDTH);
        (
            filled.floor(),
            TIGHT_CHANNEL_GAP,
            TIGHT_CHANNEL_PAD_X,
            visible,
        )
    };

    let max_first = total_channels.saturating_sub(visible_channels);
    let clamped_first = first_channel.min(max_first);
    let fitting_columns = fit_for(channel_width, channel_pad_x);

    ChannelLayout {
        channel_width,
        channel_gap,
        channel_pad_x,
        visible_channels,
        first_channel: clamped_first,
        total_channels,
        fitting_columns,
    }
}

fn format_tracker_position(
    order: u8,
    pattern: u8,
    row: u32,
    window_lo: u32,
    rows_len: usize,
    row_capacity: usize,
) -> String {
    let mut out = format!("ORD {order:02X} · PAT {pattern:02X} · ROW {row:02X}");
    // Omit the total when the window slid or filled the entire row budget, since the
    // host clamps oversized patterns to `pattern_row_budget` and the full length is unknown.
    if window_lo == 0 && rows_len > 0 && rows_len < row_capacity {
        let _ = write!(out, "/{rows_len:02X}");
    }
    out
}

fn columns_fitting(columns: &[GridColumn], chars: usize) -> usize {
    if columns.is_empty() {
        return 0;
    }
    let mut used = 0;
    let mut fit = 0;
    for col in columns {
        let need = usize::from(col.width) + usize::from(fit > 0);
        if fit > 0 && used + need > chars {
            break;
        }
        used += need;
        fit += 1;
    }
    fit
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn visible_row_count(grid_height: f32) -> usize {
    let body_h = (grid_height - COLUMN_HEADER_HEIGHT).max(ROW_HEIGHT);
    (body_h / ROW_HEIGHT).floor() as usize
}

/// Computes the top row index (possibly negative when row 0 is centered) so `cursor`
/// sits in the vertical center of `visible_rows`.
#[must_use]
pub fn centered_top_row(cursor: u32, visible_rows: usize) -> i64 {
    let half = i64::try_from(visible_rows / 2).unwrap_or(0);
    i64::from(cursor) - half
}

/// Clamps manual vertical scroll so the pattern window remains reachable.
#[must_use]
pub fn clamp_manual_top_row(top_row: i64, window_lo: u32, rows: usize, visible_rows: usize) -> i64 {
    let half = i64::try_from(visible_rows / 2).unwrap_or(0);
    let min_top = i64::from(window_lo) - half;
    let last_row = i64::from(window_lo) + i64::try_from(rows.saturating_sub(1)).unwrap_or(0);
    let max_top = last_row - half;
    top_row.clamp(min_top, max_top.max(min_top))
}

fn format_column_header(
    ch_idx: usize,
    ch_name: Option<&str>,
    columns: &[GridColumn],
    column_labels: &[String],
    fit_cols: usize,
    out: &mut String,
) {
    out.clear();
    if fit_cols > 0 {
        for (i, col) in columns.iter().take(fit_cols).enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let width = usize::from(col.width);
            let label = column_labels
                .get(i)
                .map(String::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default_column_label(col.kind));
            let mut written = 0usize;
            for ch in label.chars().take(width) {
                out.push(ch);
                written += 1;
            }
            for _ in written..width {
                out.push(' ');
            }
        }
    } else if let Some(name) = ch_name.filter(|s| !s.is_empty()) {
        out.push_str(name);
    } else {
        let _ = write!(out, "CH {:02}", ch_idx + 1);
    }
}

const fn default_column_label(kind: retrovert_host::ffi::playback::RVColumnKind) -> &'static str {
    use retrovert_host::ffi::playback::RVColumnKind;
    match kind {
        RVColumnKind::Note => "NOT",
        RVColumnKind::Instrument => "IN",
        RVColumnKind::Volume => "VOL",
        RVColumnKind::Effect => "FX",
        RVColumnKind::Param => "PR",
        RVColumnKind::Custom => "EX",
    }
}

/// Formats one channel's cells on a single row into `out_text` and colorized `out_spans`.
pub fn format_channel_row(
    cells: &[GridCell],
    columns: &[GridColumn],
    fit_cols: usize,
    p: &Palette,
    is_active_row: bool,
    out_text: &mut String,
    out_spans: &mut Vec<TextSpan>,
) {
    out_text.clear();
    out_spans.clear();

    for (i, (cell, col)) in cells.iter().zip(columns).take(fit_cols).enumerate() {
        if i > 0 {
            out_text.push(' ');
            out_spans.push(TextSpan {
                len: 1,
                flags: 0,
                color: p.text_muted,
                bg: Color::TRANSPARENT,
            });
        }

        let start_len = out_text.len();
        let width = usize::from(col.width);
        let raw = padded_cell_str(&cell.text);
        let char_count = raw.chars().count();
        if char_count == 0 {
            for _ in 0..width {
                out_text.push('.');
            }
        } else {
            for ch in raw.chars().take(width) {
                out_text.push(ch);
            }
            for _ in char_count..width {
                out_text.push(' ');
            }
        }

        let byte_len = u32::try_from(out_text.len() - start_len).unwrap_or(0);
        out_spans.push(TextSpan {
            len: byte_len,
            flags: 0,
            color: cell_class_color(cell.class, p, is_active_row),
            bg: Color::TRANSPARENT,
        });
    }
}

fn padded_cell_str(bytes: &[u8; 16]) -> &str {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    std::str::from_utf8(&bytes[..end]).unwrap_or("")
}

fn cell_class_color(class: u8, p: &Palette, is_active_row: bool) -> Color {
    if class == CellClass::Note as u8 {
        if is_active_row {
            p.accent
        } else {
            p.text_primary
        }
    } else if class == CellClass::NoteOff as u8 {
        p.loop_marker
    } else if class == CellClass::Instrument as u8 {
        p.accent
    } else if class == CellClass::Volume as u8 {
        COLOR_VOLUME
    } else if class == CellClass::Effect as u8 {
        COLOR_EFFECT
    } else if class == CellClass::Param as u8 || class == CellClass::Custom as u8 {
        p.text_secondary
    } else {
        p.text_muted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use retrovert_host::ffi::playback::RVColumnKind;

    fn standard_columns() -> Vec<GridColumn> {
        [
            (3, RVColumnKind::Note),
            (2, RVColumnKind::Instrument),
            (3, RVColumnKind::Volume),
            (3, RVColumnKind::Effect),
        ]
        .into_iter()
        .map(|(width, kind)| GridColumn { width, kind })
        .collect()
    }

    #[test]
    fn channel_layout_adapts_tightly_to_fit_many_channels_and_scrolls_only_on_extreme_overflow() {
        let cols = standard_columns();
        let four = compute_channel_layout(1200.0, 4, &cols, 8.0, 3);
        assert_eq!(four.visible_channels, 4);
        assert_eq!(four.first_channel, 0);
        assert_eq!(four.fitting_columns, 4);
        assert_eq!(four.channel_gap, WIDE_CHANNEL_GAP);
        assert!(four.channel_width >= TIGHT_CHANNEL_THRESHOLD);
        assert!(four.channel_width <= MAX_CHANNEL_WIDTH);

        // 16 channels on 1280px fit all at once with tight spacing and trimmed trailing columns.
        let sixteen = compute_channel_layout(1280.0, 16, &cols, 7.5, 5);
        assert_eq!(sixteen.visible_channels, 16);
        assert_eq!(sixteen.first_channel, 0);
        assert_eq!(sixteen.fitting_columns, 2);
        assert_eq!(sixteen.channel_gap, TIGHT_CHANNEL_GAP);
        assert_eq!(
            sixteen.to_scope_strip().channel_width,
            sixteen.channel_width
        );
        assert_eq!(sixteen.to_scope_strip().channel_gap, sixteen.channel_gap);

        // 64 channels on 900px cannot all fit even at MIN_CHANNEL_WIDTH, so scroll activates.
        let sixty_four = compute_channel_layout(900.0, 64, &cols, 8.0, 99);
        assert!(sixty_four.visible_channels < 64);
        assert!(sixty_four.visible_channels >= 1);
        assert_eq!(sixty_four.first_channel, 64 - sixty_four.visible_channels);
        assert_eq!(
            sixty_four.to_scope_strip().first_channel,
            sixty_four.first_channel
        );

        // Scope-only tracks (no pattern columns) use MIN_SCOPE_ONLY_WIDTH.
        let scope_only = compute_channel_layout(400.0, 20, &[], 8.0, 0);
        assert_eq!(scope_only.fitting_columns, 0);
        assert!(scope_only.channel_width >= MIN_SCOPE_ONLY_WIDTH);
        assert!(scope_only.visible_channels < 20);
    }

    #[test]
    fn channel_layout_prefers_tight_mode_when_wide_padding_would_drop_a_column() {
        let cols = standard_columns();
        // 10 channels at 1150px with 7.2px glyphs: wide mode would be >= 96px but its extra
        // gap + padding drops the 4th column (Effect), whereas tight mode fits all 4.
        let ten = compute_channel_layout(1150.0, 10, &cols, 7.2, 0);
        assert_eq!(ten.visible_channels, 10);
        assert_eq!(ten.channel_gap, TIGHT_CHANNEL_GAP);
        assert_eq!(ten.fitting_columns, 4);

        // Wide first column (12 chars * 7.5px = 90px): 97px wide mode has only 85px inner
        // width with wide padding, so tight mode is chosen instead.
        let wide_first = [GridColumn {
            width: 12,
            kind: RVColumnKind::Custom,
        }];
        let four_wide = compute_channel_layout(440.0, 4, &wide_first, 7.5, 0);
        assert_eq!(four_wide.channel_gap, TIGHT_CHANNEL_GAP);
        assert_eq!(four_wide.visible_channels, 4);
    }

    #[test]
    fn format_tracker_position_omits_total_when_window_slides_or_hits_budget() {
        // Full 64-row pattern inside a 1024-row buffer shows `/40`.
        assert_eq!(
            format_tracker_position(1, 2, 0x10, 0, 64, 1_024),
            "ORD 01 · PAT 02 · ROW 10/40"
        );
        // Window filled the row budget (possible truncation from e.g. 1714 rows): omit total.
        assert_eq!(
            format_tracker_position(1, 2, 0x10, 0, 1_024, 1_024),
            "ORD 01 · PAT 02 · ROW 10"
        );
        // Slid window (`window_lo > 0`): omit total.
        assert_eq!(
            format_tracker_position(1, 2, 0x250, 88, 1_024, 1_024),
            "ORD 01 · PAT 02 · ROW 250"
        );
        // Empty grid: omit total.
        assert_eq!(
            format_tracker_position(0, 0, 0, 0, 0, 0),
            "ORD 00 · PAT 00 · ROW 00"
        );
    }

    #[test]
    fn centered_top_row_centers_cursor_and_clamp_keeps_window_reachable() {
        assert_eq!(centered_top_row(0, 20), -10);
        assert_eq!(centered_top_row(16, 20), 6);
        assert_eq!(clamp_manual_top_row(-100, 0, 64, 20), -10);
        assert_eq!(clamp_manual_top_row(200, 0, 64, 20), 53);
    }

    #[test]
    fn format_channel_row_aligns_columns_and_colors_by_cell_class() {
        let cols = standard_columns();
        let mut note = [0u8; 16];
        note[..3].copy_from_slice(b"C-4");
        let mut inst = [0u8; 16];
        inst[..2].copy_from_slice(b"01");
        let cells = [
            GridCell {
                class: CellClass::Note as u8,
                text: note,
            },
            GridCell {
                class: CellClass::Instrument as u8,
                text: inst,
            },
            GridCell::default(),
            GridCell::default(),
        ];

        let palette = Palette::modern();
        let mut text = String::new();
        let mut spans = Vec::new();
        format_channel_row(&cells, &cols, 4, &palette, false, &mut text, &mut spans);

        assert_eq!(text, "C-4 01 ... ...");
        // 4 cells + 3 spaces = 7 spans, total bytes == text.len().
        assert_eq!(spans.len(), 7);
        let span_bytes: u32 = spans.iter().map(|s| s.len).sum();
        assert_eq!(span_bytes as usize, text.len());
        assert_eq!(spans[0].color, palette.text_primary);
        assert_eq!(spans[2].color, palette.accent);
        assert_eq!(spans[4].color, palette.text_muted);

        // Active row highlights Note in accent color.
        format_channel_row(&cells, &cols, 4, &palette, true, &mut text, &mut spans);
        assert_eq!(spans[0].color, palette.accent);
    }

    #[test]
    fn channel_layout_caps_wide_and_max_width_columns_without_panicking() {
        // 16 two-char columns = 47 chars (> MAX_CHANNEL_WIDTH at 8px/char).
        let sixteen_cols: Vec<GridColumn> = (0..16)
            .map(|_| GridColumn {
                width: 2,
                kind: RVColumnKind::Effect,
            })
            .collect();
        let single_ch = compute_channel_layout(1200.0, 1, &sixteen_cols, 8.0, 0);
        assert!((single_ch.channel_width - MAX_CHANNEL_WIDTH).abs() < f32::EPSILON);
        assert_eq!(single_ch.visible_channels, 1);
        assert!(single_ch.fitting_columns >= 1);
        assert!(single_ch.fitting_columns < 16);

        let multi_ch = compute_channel_layout(900.0, 8, &sixteen_cols, 8.0, 0);
        assert!(multi_ch.channel_width <= MAX_CHANNEL_WIDTH);
        assert_eq!(multi_ch.visible_channels, 8);
        assert!(multi_ch.fitting_columns >= 1);
        assert!(multi_ch.fitting_columns < 16);

        // Single column with u8::MAX char_width must also clamp safely.
        let huge_col = [GridColumn {
            width: u8::MAX,
            kind: RVColumnKind::Custom,
        }];
        let huge_single = compute_channel_layout(1200.0, 1, &huge_col, 8.0, 0);
        assert!((huge_single.channel_width - MAX_CHANNEL_WIDTH).abs() < f32::EPSILON);
        assert_eq!(huge_single.fitting_columns, 1);

        let huge_multi = compute_channel_layout(900.0, 4, &huge_col, 8.0, 0);
        assert!(huge_multi.channel_width <= MAX_CHANNEL_WIDTH);
        assert!(huge_multi.visible_channels >= 1);
    }

    #[test]
    fn toggle_follow_off_seeds_manual_top_row_at_current_cursor() {
        let mut view = TrackerView::new();
        assert!(view.follow_playback);
        assert_eq!(view.manual_top_row, 0);

        view.toggle_follow(40, 0, 64, 20);
        assert!(!view.follow_playback);
        assert_eq!(view.manual_top_row, 30);

        view.toggle_follow(40, 0, 64, 20);
        assert!(view.follow_playback);
    }

    #[test]
    fn format_column_header_pads_and_truncates_into_scratch_buffer() {
        let cols = standard_columns();
        let labels = vec![
            "NOTE".to_owned(),
            "I".to_owned(),
            String::new(),
            "FX".to_owned(),
        ];
        let mut out = String::new();
        format_column_header(0, Some("Ch 1"), &cols, &labels, 4, &mut out);
        assert_eq!(out, "NOT I  VOL FX ");
    }
}
