//! Oscilloscope and VU peak view implemented purely against `retrovert-view-api`,
//! `retrovert-messages`, and `retrovert-ui-service` (zero direct `flowi` or `AudioSession`
//! dependency).

use retrovert_messages::{RequestViz, ScopeChannelView, VizFrame};
use retrovert_ui_service::{
    UiAxisLine, UiBundle, UiCanvasConfig, UiContainerConfig, UiFontRole, UiLayoutDirection,
    UiPalette, UiPanelConfig, UiPoint, UiRect, UiScrollAreaConfig, UiSizeMode, UiStroke,
    UiTextConfig,
};
use retrovert_view_api::{
    ServiceHandle, Services, SettingDesc, SettingsFacade, SettingsService, View, ViewSession,
};

use crate::model::is_master_channel;

/// Settings module id registered by [`ScopesPluginView`].
pub const SCOPES_SETTINGS_MODULE: &str = "retrovert.scopes";

const SETTING_MAX_VOICES: &str = "max_visible_voices";
const SETTING_GRID_DIVISIONS: &str = "grid_divisions";
const SETTING_TRACE_WIDTH: &str = "trace_width";
const SETTING_ROW_HEIGHT: &str = "row_height";
const SETTING_SHOW_PEAKS: &str = "show_peaks";

const DEFAULT_MAX_VISIBLE_VOICES: usize = 0;
const MAX_VOICES_RANGE: (i32, i32) = (0, 64);
const SCOPES_COLUMNS: usize = 4;
const SCOPES_GRID_GAP: f32 = 12.0;
const DEFAULT_SCOPES_ROW_HEIGHT: f32 = 248.0;
const ROW_HEIGHT_RANGE: (f32, f32) = (140.0, 420.0);
const MIN_MULTI_ROW_CARD_H: f32 = 112.0;
const COMPACT_CARD_THRESHOLD: f32 = 150.0;
const CARD_HEADER_EST_H: f32 = 15.0;
const CARD_FOOTER_EST_H: f32 = 14.0;
const FALLBACK_SCOPE_W: f32 = 260.0;
const FALLBACK_SCOPE_H: f32 = 160.0;
const PEAK_BAR_W: f32 = 42.0;
const PEAK_BAR_H: f32 = 6.0;
const DEFAULT_GRID_DIVISIONS: u8 = 4;
const GRID_DIVISIONS_RANGE: (i32, i32) = (0, 8);
const DEFAULT_TRACE_WIDTH: f32 = 1.8;
const TRACE_WIDTH_RANGE: (f32, f32) = (0.5, 4.0);
const DEFAULT_SHOW_PEAKS: bool = true;

#[derive(Clone, Copy, Debug)]
struct ScopesConfig {
    max_visible_voices: usize,
    grid_divisions: u8,
    trace_width: f32,
    row_height: f32,
    show_peaks: bool,
}

impl Default for ScopesConfig {
    fn default() -> Self {
        Self {
            max_visible_voices: DEFAULT_MAX_VISIBLE_VOICES,
            grid_divisions: DEFAULT_GRID_DIVISIONS,
            trace_width: DEFAULT_TRACE_WIDTH,
            row_height: DEFAULT_SCOPES_ROW_HEIGHT,
            show_peaks: DEFAULT_SHOW_PEAKS,
        }
    }
}

/// Geometry and horizontal scroll window for [`ScopesLayoutMode::ChannelStrip`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChannelStripSpec {
    /// Width of the left row-number gutter in logical pixels.
    pub gutter_width: f32,
    /// Width of each channel scope card in logical pixels.
    pub channel_width: f32,
    /// Horizontal gap between the gutter and each channel card in logical pixels.
    pub channel_gap: f32,
    /// First visible channel index (horizontal scroll offset).
    pub first_channel: usize,
    /// Maximum number of visible channels in the current viewport.
    pub visible_channels: usize,
    /// Total number of channels in the tracker layout.
    pub total_channels: usize,
    /// Height of the scope strip in logical pixels.
    pub strip_height: f32,
}

/// Layout mode controlling how [`ScopesPluginView`] arranges voice scope cards.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ScopesLayoutMode {
    /// Multi-column responsive grid (used in Now Playing).
    #[default]
    Grid,
    /// Single horizontal row of fixed-width scope cards aligned directly above
    /// tracker channel columns, scrolling horizontally in lockstep.
    ChannelStrip(ChannelStripSpec),
}

/// Multi-channel oscilloscope and peak meter row driven solely by `RequestViz` and `VizFrame`.
pub struct ScopesPluginView {
    ui: UiBundle,
    settings: Option<ServiceHandle<SettingsService>>,
    config: ScopesConfig,
    layout_mode: ScopesLayoutMode,
    voice_indices: Vec<usize>,
    points: Vec<UiPoint>,
}

impl ScopesPluginView {
    /// Creates a new scopes view instance using host-provided UI services.
    #[must_use]
    pub fn create(services: &Services<'_>) -> Option<Self> {
        let ui = UiBundle::from_services(services)?;
        let settings = services.get::<SettingsService>();
        let config = settings.map_or_else(ScopesConfig::default, |handle| {
            let facade = services.borrow(&handle);
            Self::register_settings(facade);
            Self::read_config(facade)
        });
        Some(Self {
            ui,
            settings,
            config,
            layout_mode: ScopesLayoutMode::Grid,
            voice_indices: Vec::new(),
            points: Vec::new(),
        })
    }

    /// Updates how scope cards are laid out on subsequent frames.
    pub fn set_layout_mode(&mut self, mode: ScopesLayoutMode) {
        self.layout_mode = mode;
    }

    fn register_settings(settings: SettingsFacade<'_>) {
        let entries = [
            SettingDesc::int(
                SETTING_MAX_VOICES,
                "Visible Voices",
                i32::try_from(DEFAULT_MAX_VISIBLE_VOICES).unwrap_or(0),
                Some(MAX_VOICES_RANGE),
            )
            .desc("Maximum number of oscilloscope voice cards displayed (0 shows all voices).")
            .group("Layout"),
            SettingDesc::float(
                SETTING_ROW_HEIGHT,
                "Row Height",
                DEFAULT_SCOPES_ROW_HEIGHT,
                Some(ROW_HEIGHT_RANGE),
            )
            .desc("Height of the oscilloscope strip in logical pixels.")
            .group("Layout"),
            SettingDesc::int(
                SETTING_GRID_DIVISIONS,
                "Grid Divisions",
                i32::from(DEFAULT_GRID_DIVISIONS),
                Some(GRID_DIVISIONS_RANGE),
            )
            .desc("Number of background graticule divisions (0 hides the grid).")
            .group("Trace"),
            SettingDesc::float(
                SETTING_TRACE_WIDTH,
                "Trace Width",
                DEFAULT_TRACE_WIDTH,
                Some(TRACE_WIDTH_RANGE),
            )
            .desc("Stroke width of the oscilloscope waveform trace.")
            .group("Trace"),
            SettingDesc::bool(SETTING_SHOW_PEAKS, "Show Peak Meters", DEFAULT_SHOW_PEAKS)
                .desc("Show per-voice numeric and bar VU peak meters below each trace.")
                .group("Meters"),
        ];
        if let Err(err) = settings.register(
            SCOPES_SETTINGS_MODULE,
            "Scopes",
            Some("Plugins"),
            &entries,
        ) {
            log::warn!("scopes plugin failed to register settings: {err:?}");
        }
    }

    fn read_config(settings: SettingsFacade<'_>) -> ScopesConfig {
        let defaults = ScopesConfig::default();
        let read_int = |key, (lo, hi): (i32, i32)| {
            settings
                .get_int(SCOPES_SETTINGS_MODULE, key)
                .map(|v| v.clamp(lo, hi))
        };
        let read_float = |key, (lo, hi): (f32, f32), fallback| {
            settings
                .get_float(SCOPES_SETTINGS_MODULE, key)
                .filter(|v| v.is_finite())
                .map_or(fallback, |v| v.clamp(lo, hi))
        };
        ScopesConfig {
            max_visible_voices: read_int(SETTING_MAX_VOICES, MAX_VOICES_RANGE)
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(defaults.max_visible_voices),
            grid_divisions: read_int(SETTING_GRID_DIVISIONS, GRID_DIVISIONS_RANGE)
                .and_then(|v| u8::try_from(v).ok())
                .unwrap_or(defaults.grid_divisions),
            trace_width: read_float(SETTING_TRACE_WIDTH, TRACE_WIDTH_RANGE, defaults.trace_width),
            row_height: read_float(SETTING_ROW_HEIGHT, ROW_HEIGHT_RANGE, defaults.row_height),
            show_peaks: settings
                .get_bool(SCOPES_SETTINGS_MODULE, SETTING_SHOW_PEAKS)
                .unwrap_or(defaults.show_peaks),
        }
    }

    fn draw_empty_state(&self, ctx: &retrovert_ui_service::UiContext<'_>) {
        ctx.core.panel(
            UiPanelConfig {
                direction: UiLayoutDirection::Column as u32,
                width_mode: UiSizeMode::Grow as u32,
                height_mode: UiSizeMode::Fixed as u32,
                height: self.config.row_height,
                padding: 12.0,
                gap: 8.0,
                bg_rgba: ctx.palette.surface_elevated,
                border_rgba: ctx.palette.border,
                corner_radius: 8.0,
                ..UiPanelConfig::default()
            },
            || {
                ctx.core.text_styled_with(
                    "SCOPES",
                    UiTextConfig {
                        color_rgba: ctx.palette.accent,
                        font_size: 11.0,
                        letter_spacing: 1.0,
                        font_role: UiFontRole::Mono as u32,
                        elide: false,
                    },
                );
                ctx.core
                    .text_colored("Waiting for audio scopes...", ctx.palette.text_secondary);
            },
        );
    }

    fn draw_card_header(
        ctx: &retrovert_ui_service::UiContext<'_>,
        idx: usize,
        name: &str,
        color: u32,
    ) {
        ctx.core.row(
            UiContainerConfig {
                gap: 8.0,
                padding: 0.0,
            },
            || {
                let title = format!("VOICE {}", idx + 1);
                ctx.core.text_styled_with(
                    &title,
                    UiTextConfig {
                        color_rgba: color,
                        font_size: 11.0,
                        letter_spacing: 1.0,
                        font_role: UiFontRole::Mono as u32,
                        elide: false,
                    },
                );
                if !name.is_empty() {
                    ctx.core.text_styled_with(
                        name,
                        UiTextConfig {
                            color_rgba: ctx.palette.text_secondary,
                            font_size: 11.0,
                            letter_spacing: 0.0,
                            font_role: UiFontRole::Ui as u32,
                            elide: true,
                        },
                    );
                }
                ctx.core.flex_spacer();
            },
        );
    }

    fn draw_card_footer(ctx: &retrovert_ui_service::UiContext<'_>, idx: usize, clamped_peak: f32) {
        let peak_id = format!("voice_peak_{idx}");
        ctx.core.row(
            UiContainerConfig {
                gap: 8.0,
                padding: 0.0,
            },
            || {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let pct = (clamped_peak * 100.0).round() as u32;
                let peak_label = format!("PEAK {pct:>3}%");
                ctx.core.text_styled_with(
                    &peak_label,
                    UiTextConfig {
                        color_rgba: ctx.palette.text_secondary,
                        font_size: 10.0,
                        letter_spacing: 0.0,
                        font_role: UiFontRole::Mono as u32,
                        elide: false,
                    },
                );
                ctx.core.flex_spacer();
                ctx.canvas.canvas(
                    peak_id.as_str(),
                    UiCanvasConfig {
                        width: PEAK_BAR_W,
                        height: PEAK_BAR_H,
                        bg_rgba: 0,
                    },
                    |_| {
                        ctx.canvas.fill_rect(
                            UiRect {
                                x: 0.0,
                                y: 1.0,
                                w: PEAK_BAR_W,
                                h: 4.0,
                            },
                            ctx.palette.border,
                        );
                        if clamped_peak > 0.01 {
                            let lit = (PEAK_BAR_W * clamped_peak).max(2.0);
                            ctx.canvas.fill_rect(
                                UiRect {
                                    x: 0.0,
                                    y: 1.0,
                                    w: lit,
                                    h: 4.0,
                                },
                                peak_meter_color(&ctx.palette, clamped_peak),
                            );
                        }
                    },
                );
            },
        );
    }

    fn draw_voice_card(
        &mut self,
        ctx: &retrovert_ui_service::UiContext<'_>,
        idx: usize,
        channel: ScopeChannelView<'_>,
        card_h: f32,
    ) {
        let color = voice_color(&ctx.palette, idx);
        let scope_id = format!("voice_scope_{idx}");
        let peak = channel.peak();
        let clamped_peak = if peak.is_finite() {
            peak.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let compact = card_h < COMPACT_CARD_THRESHOLD;
        let (padding, gap) = if compact { (8.0, 4.0) } else { (12.0, 8.0) };
        let fallback_h = estimate_canvas_height(card_h, padding, gap, self.config.show_peaks);

        ctx.core.panel(
            UiPanelConfig {
                direction: UiLayoutDirection::Column as u32,
                width_mode: UiSizeMode::Grow as u32,
                height_mode: UiSizeMode::Grow as u32,
                padding,
                gap,
                bg_rgba: ctx.palette.surface_elevated,
                border_rgba: ctx.palette.border,
                corner_radius: 8.0,
                ..UiPanelConfig::default()
            },
            || {
                Self::draw_card_header(ctx, idx, channel.name(), color);

                ctx.canvas.canvas(
                    scope_id.as_str(),
                    UiCanvasConfig {
                        width: 0.0,
                        height: 0.0,
                        bg_rgba: 0,
                    },
                    |input| {
                        let w = if input.width > 1.0 {
                            input.width
                        } else {
                            FALLBACK_SCOPE_W
                        };
                        let h = if input.height > 1.0 {
                            input.height
                        } else {
                            fallback_h
                        };
                        self.draw_scope_trace(ctx, &channel, w, h, color);
                    },
                );

                if self.config.show_peaks {
                    Self::draw_card_footer(ctx, idx, clamped_peak);
                }
            },
        );
    }

    fn draw_scope_rows<'a>(
        &mut self,
        ctx: &retrovert_ui_service::UiContext<'_>,
        channels: msg::ArrayView<'a, ScopeChannelView<'a>>,
        channel_count: usize,
        layout: GridLayout,
    ) {
        for row in 0..layout.rows {
            let start = row * layout.cols;
            let end = (start + layout.cols).min(channel_count);
            self.draw_scope_row(ctx, channels, start, end, layout.cols, layout.card_h);
        }
    }

    fn draw_scope_row<'a>(
        &mut self,
        ctx: &retrovert_ui_service::UiContext<'_>,
        channels: msg::ArrayView<'a, ScopeChannelView<'a>>,
        start: usize,
        end: usize,
        cols: usize,
        card_h: f32,
    ) {
        ctx.core.panel(
            UiPanelConfig {
                direction: UiLayoutDirection::Row as u32,
                width_mode: UiSizeMode::Grow as u32,
                height_mode: UiSizeMode::Fixed as u32,
                height: card_h,
                gap: SCOPES_GRID_GAP,
                padding: 0.0,
                ..UiPanelConfig::default()
            },
            || {
                for slot in start..end {
                    if let Some(&src_idx) = self.voice_indices.get(slot) {
                        if let Some(ch) = channels.get(src_idx) {
                            self.draw_voice_card(ctx, slot, ch, card_h);
                        }
                    }
                }
                let rendered = end.saturating_sub(start);
                for _ in rendered..cols {
                    ctx.core.flex_spacer();
                }
            },
        );
    }

    fn draw_scope_trace(
        &mut self,
        ctx: &retrovert_ui_service::UiContext<'_>,
        channel: &ScopeChannelView<'_>,
        w: f32,
        h: f32,
        color: u32,
    ) {
        let grid = ctx.palette.scope_grid;
        for i in 1_u8..self.config.grid_divisions {
            let ratio = f32::from(i) / f32::from(self.config.grid_divisions);
            ctx.canvas.vline(UiAxisLine {
                x: w * ratio,
                y: 0.0,
                length: h,
                color_rgba: grid,
            });
            ctx.canvas.hline(UiAxisLine {
                x: 0.0,
                y: h * ratio,
                length: w,
                color_rgba: grid,
            });
        }

        let mid_y = h * 0.5;
        let amp = (h * 0.42).max(1.0);
        let samples = channel.samples();
        let len = samples.len();
        if len < 2 {
            ctx.canvas.hline(UiAxisLine {
                x: 0.0,
                y: mid_y,
                length: w,
                color_rgba: color,
            });
            return;
        }

        self.points.clear();
        self.points.reserve(len);
        #[allow(clippy::cast_precision_loss)]
        let denom = (len - 1) as f32;
        for i in 0..len {
            let raw = samples.get(i).unwrap_or(0.0);
            let sample = if raw.is_finite() {
                raw.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            #[allow(clippy::cast_precision_loss)]
            let x = (i as f32 / denom) * w;
            self.points.push(UiPoint {
                x,
                y: mid_y - sample * amp,
            });
        }

        ctx.canvas.polyline(
            &self.points,
            UiStroke {
                width: self.config.trace_width,
                color_rgba: color,
            },
        );
    }

    fn draw_channel_strip(
        &mut self,
        ctx: &retrovert_ui_service::UiContext<'_>,
        viz: Option<&retrovert_messages::VizFrameView<'_>>,
        spec: ChannelStripSpec,
    ) {
        let channels = viz.map(retrovert_messages::VizFrameView::channels);
        let end = spec
            .first_channel
            .saturating_add(spec.visible_channels)
            .min(spec.total_channels);

        ctx.core.panel(
            UiPanelConfig {
                direction: UiLayoutDirection::Row as u32,
                width_mode: UiSizeMode::Grow as u32,
                height_mode: UiSizeMode::Fixed as u32,
                height: spec.strip_height,
                gap: spec.channel_gap,
                padding: 0.0,
                ..UiPanelConfig::default()
            },
            || {
                // Left gutter aligned above the tracker row-number column.
                ctx.core.panel(
                    UiPanelConfig {
                        direction: UiLayoutDirection::Column as u32,
                        width_mode: UiSizeMode::Fixed as u32,
                        width: spec.gutter_width,
                        height_mode: UiSizeMode::Grow as u32,
                        padding: 6.0,
                        gap: 2.0,
                        bg_rgba: ctx.palette.surface_base,
                        border_rgba: ctx.palette.border,
                        corner_radius: 6.0,
                        ..UiPanelConfig::default()
                    },
                    || {
                        ctx.core.text_styled_with(
                            "CH",
                            UiTextConfig {
                                color_rgba: ctx.palette.text_secondary,
                                font_size: 10.0,
                                letter_spacing: 1.0,
                                font_role: UiFontRole::Mono as u32,
                                elide: false,
                            },
                        );
                    },
                );

                for idx in spec.first_channel..end {
                    let channel = channels.and_then(|arr| {
                        let &src_idx = self.voice_indices.get(idx)?;
                        arr.get(src_idx)
                    });
                    self.draw_strip_card(ctx, idx, channel, spec.channel_width, spec.strip_height);
                }
            },
        );
    }

    fn draw_strip_card_header(
        ctx: &retrovert_ui_service::UiContext<'_>,
        idx: usize,
        name: Option<&str>,
        color: u32,
        clamped_peak: f32,
        show_peaks: bool,
    ) {
        ctx.core.row(
            UiContainerConfig {
                gap: 6.0,
                padding: 0.0,
            },
            || {
                let title = format!("CH {:02}", idx + 1);
                ctx.core.text_styled_with(
                    &title,
                    UiTextConfig {
                        color_rgba: color,
                        font_size: 10.0,
                        letter_spacing: 0.5,
                        font_role: UiFontRole::Mono as u32,
                        elide: false,
                    },
                );
                if let Some(label) = name.filter(|s| !s.is_empty()) {
                    ctx.core.text_styled_with(
                        label,
                        UiTextConfig {
                            color_rgba: ctx.palette.text_secondary,
                            font_size: 10.0,
                            letter_spacing: 0.0,
                            font_role: UiFontRole::Ui as u32,
                            elide: true,
                        },
                    );
                }
                ctx.core.flex_spacer();
                if show_peaks {
                    let peak_id = format!("tracker_peak_{idx}");
                    ctx.canvas.canvas(
                        peak_id.as_str(),
                        UiCanvasConfig {
                            width: 28.0,
                            height: PEAK_BAR_H,
                            bg_rgba: 0,
                        },
                        |_| {
                            ctx.canvas.fill_rect(
                                UiRect {
                                    x: 0.0,
                                    y: 1.0,
                                    w: 28.0,
                                    h: 4.0,
                                },
                                ctx.palette.border,
                            );
                            if clamped_peak > 0.01 {
                                let lit = (28.0 * clamped_peak).max(2.0);
                                ctx.canvas.fill_rect(
                                    UiRect {
                                        x: 0.0,
                                        y: 1.0,
                                        w: lit,
                                        h: 4.0,
                                    },
                                    peak_meter_color(&ctx.palette, clamped_peak),
                                );
                            }
                        },
                    );
                }
            },
        );
    }

    fn draw_strip_card(
        &mut self,
        ctx: &retrovert_ui_service::UiContext<'_>,
        idx: usize,
        channel: Option<ScopeChannelView<'_>>,
        channel_width: f32,
        strip_height: f32,
    ) {
        let color = voice_color(&ctx.palette, idx);
        let scope_id = format!("tracker_scope_{idx}");
        let peak = channel.as_ref().map_or(0.0, ScopeChannelView::peak);
        let clamped_peak = if peak.is_finite() {
            peak.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let fallback_h = (strip_height - 30.0).max(24.0);

        ctx.core.panel(
            UiPanelConfig {
                direction: UiLayoutDirection::Column as u32,
                width_mode: UiSizeMode::Fixed as u32,
                width: channel_width,
                height_mode: UiSizeMode::Grow as u32,
                padding: 6.0,
                gap: 4.0,
                bg_rgba: ctx.palette.surface_elevated,
                border_rgba: ctx.palette.border,
                corner_radius: 6.0,
                ..UiPanelConfig::default()
            },
            || {
                Self::draw_strip_card_header(
                    ctx,
                    idx,
                    channel.as_ref().map(ScopeChannelView::name),
                    color,
                    clamped_peak,
                    self.config.show_peaks,
                );

                ctx.canvas.canvas(
                    scope_id.as_str(),
                    UiCanvasConfig {
                        width: 0.0,
                        height: 0.0,
                        bg_rgba: 0,
                    },
                    |input| {
                        let w = if input.width > 1.0 {
                            input.width
                        } else {
                            (channel_width - 12.0).max(24.0)
                        };
                        let h = if input.height > 1.0 {
                            input.height
                        } else {
                            fallback_h
                        };
                        if let Some(ch) = channel.as_ref() {
                            self.draw_scope_trace(ctx, ch, w, h, color);
                        } else {
                            self.draw_flat_trace(ctx, w, h, ctx.palette.border);
                        }
                    },
                );
            },
        );
    }

    fn draw_flat_trace(
        &self,
        ctx: &retrovert_ui_service::UiContext<'_>,
        w: f32,
        h: f32,
        color: u32,
    ) {
        let grid = ctx.palette.scope_grid;
        for i in 1_u8..self.config.grid_divisions {
            let ratio = f32::from(i) / f32::from(self.config.grid_divisions);
            ctx.canvas.vline(UiAxisLine {
                x: w * ratio,
                y: 0.0,
                length: h,
                color_rgba: grid,
            });
            ctx.canvas.hline(UiAxisLine {
                x: 0.0,
                y: h * ratio,
                length: w,
                color_rgba: grid,
            });
        }
        ctx.canvas.hline(UiAxisLine {
            x: 0.0,
            y: h * 0.5,
            length: w,
            color_rgba: color,
        });
    }
    fn populate_voice_indices(&mut self, viz: Option<&retrovert_messages::VizFrameView<'_>>) {
        self.voice_indices.clear();
        let Some(frame) = viz else {
            return;
        };
        let channels = frame.channels();
        let total = channels.len();
        for idx in 0..total {
            if let Some(ch) = channels.get(idx) {
                if !is_master_channel(ch.name()) {
                    self.voice_indices.push(idx);
                }
            }
        }
        // Keep master scopes as a fallback when a decoder exposes only master output(s).
        if self.voice_indices.is_empty() {
            self.voice_indices.extend(0..total);
        }
    }
}

impl View for ScopesPluginView {
    fn update(&mut self, session: &ViewSession<'_>) {
        // Renew the per-frame visualization lease while this view is rendered.
        session.send::<RequestViz>(|b| {
            RequestViz::write(b);
        });

        let ctx = self.ui.borrow(session);
        let viz = session.latest::<VizFrame>();
        self.populate_voice_indices(viz.as_ref());

        if let ScopesLayoutMode::ChannelStrip(spec) = self.layout_mode {
            self.draw_channel_strip(&ctx, viz.as_ref(), spec);
            return;
        }
        let channel_count = if self.config.max_visible_voices == 0 {
            self.voice_indices.len()
        } else {
            self.voice_indices.len().min(self.config.max_visible_voices)
        };

        if let Some(frame) = viz.filter(|_| channel_count > 0) {
            let channels = frame.channels();
            let layout = compute_grid_layout(channel_count, self.config.row_height);
            if layout.rows == 1 {
                self.draw_scope_row(&ctx, channels, 0, channel_count, layout.cols, layout.card_h);
            } else if layout.scrollable {
                ctx.core.scroll_area(
                    UiScrollAreaConfig {
                        width_mode: UiSizeMode::Grow as u32,
                        height_mode: UiSizeMode::Fixed as u32,
                        height: self.config.row_height,
                        gap: SCOPES_GRID_GAP,
                        padding: 0.0,
                        show_scrollbar: true,
                        ..UiScrollAreaConfig::default()
                    },
                    || {
                        self.draw_scope_rows(&ctx, channels, channel_count, layout);
                    },
                );
            } else {
                ctx.core.panel(
                    UiPanelConfig {
                        direction: UiLayoutDirection::Column as u32,
                        width_mode: UiSizeMode::Grow as u32,
                        height_mode: UiSizeMode::Fixed as u32,
                        height: self.config.row_height,
                        gap: SCOPES_GRID_GAP,
                        padding: 0.0,
                        ..UiPanelConfig::default()
                    },
                    || {
                        self.draw_scope_rows(&ctx, channels, channel_count, layout);
                    },
                );
            }
        } else {
            self.draw_empty_state(&ctx);
        }
    }

    fn settings_updated(&mut self, session: &ViewSession<'_>) {
        if let Some(handle) = self.settings {
            self.config = Self::read_config(session.service(&handle));
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct GridLayout {
    cols: usize,
    rows: usize,
    card_h: f32,
    scrollable: bool,
}

fn compute_grid_layout(channel_count: usize, strip_h: f32) -> GridLayout {
    if channel_count <= SCOPES_COLUMNS {
        return GridLayout {
            cols: channel_count.max(1),
            rows: 1,
            card_h: strip_h,
            scrollable: false,
        };
    }
    let rows = channel_count.div_ceil(SCOPES_COLUMNS);
    #[allow(clippy::cast_precision_loss)]
    let fit_h = (strip_h - SCOPES_GRID_GAP * (rows - 1) as f32) / rows as f32;
    if fit_h >= MIN_MULTI_ROW_CARD_H {
        GridLayout {
            cols: SCOPES_COLUMNS,
            rows,
            card_h: fit_h,
            scrollable: false,
        }
    } else {
        GridLayout {
            cols: SCOPES_COLUMNS,
            rows,
            card_h: MIN_MULTI_ROW_CARD_H,
            scrollable: true,
        }
    }
}

fn estimate_canvas_height(card_h: f32, padding: f32, gap: f32, show_peaks: bool) -> f32 {
    let chrome_gaps = if show_peaks { 2.0 } else { 1.0 };
    let footer = if show_peaks { CARD_FOOTER_EST_H } else { 0.0 };
    let est = card_h - padding * 2.0 - gap * chrome_gaps - CARD_HEADER_EST_H - footer;
    if est.is_finite() && est > 1.0 {
        est
    } else {
        FALLBACK_SCOPE_H
    }
}

const fn voice_color(palette: &UiPalette, index: usize) -> u32 {
    let colors = [
        palette.scope_trace,
        palette.border_focus,
        palette.accent,
        palette.text_primary,
    ];
    colors[index % colors.len()]
}

const fn peak_meter_color(palette: &UiPalette, peak: f32) -> u32 {
    if peak >= 0.9 {
        palette.meter_clip
    } else if peak >= 0.7 {
        palette.meter_warn
    } else {
        palette.meter_ok
    }
}

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;
    use crate::player_session::{SharedAudioFrame, WorkerStatus};
    use crate::services::HostServices;
    use crate::session::SessionBridge;
    use retrovert_present::ScopeTrace;
    use retrovert_ui_service::host::{
        UiCanvasAdapter, UiCanvasHost, UiCanvasPolicy, UiCoreAdapter, UiCoreHost, UiCorePolicy,
    };
    use retrovert_ui_service::sys::{
        UiCanvas, UiCanvasInput, UiCore, UiFilePickerResult, UiRgbaImageDesc, UiScrollAreaConfig,
        UiSignal,
    };
    use retrovert_ui_service::{DARK_PALETTE, ServiceVtable, UiOverlayDrawerConfig};
    use retrovert_view_api::ffi::RvGetService;
    use std::cell::RefCell;
    use std::ffi::{CStr, c_char, c_void};
    use std::num::NonZeroU64;
    use std::rc::Rc;

    #[derive(Default)]
    struct RecordedDraw {
        texts: Vec<String>,
        polylines: Vec<Vec<(f32, f32)>>,
        hlines: usize,
        vlines: usize,
        fill_rects: Vec<(f32, f32)>,
        canvas_ids: Vec<String>,
        scroll_begins: usize,
        flex_spacers: usize,
    }

    struct RecordingCore(Rc<RefCell<RecordedDraw>>);
    struct RecordingCanvas(Rc<RefCell<RecordedDraw>>);
    struct NoopPolicy;

    impl UiCorePolicy for NoopPolicy {
        fn allow_call(&mut self, _: &'static str) -> bool {
            true
        }
        fn on_panic(&mut self, slot: &'static str) {
            panic!("UiCore::{slot} panicked");
        }
    }
    impl UiCanvasPolicy for NoopPolicy {
        fn allow_call(&mut self, _: &'static str) -> bool {
            true
        }
        fn on_panic(&mut self, slot: &'static str) {
            panic!("UiCanvas::{slot} panicked");
        }
    }

    impl UiCoreHost for RecordingCore {
        fn text(&mut self, t: &str) {
            self.0.borrow_mut().texts.push(t.to_owned());
        }
        fn text_colored(&mut self, t: &str, _: u32) {
            self.0.borrow_mut().texts.push(t.to_owned());
        }
        fn text_styled(&mut self, t: &str, _: UiTextConfig) {
            self.0.borrow_mut().texts.push(t.to_owned());
        }
        fn text_mono_colored(&mut self, t: &str, _: u32) {
            self.0.borrow_mut().texts.push(t.to_owned());
        }
        fn button(&mut self, _: &str) -> UiSignal {
            UiSignal::default()
        }
        fn button_toggle(&mut self, _: &str, _: bool) -> UiSignal {
            UiSignal::default()
        }
        fn begin_row(&mut self, _: UiContainerConfig) {}
        fn end_row(&mut self) {}
        fn begin_column(&mut self, _: UiContainerConfig) {}
        fn end_column(&mut self) {}
        fn begin_panel(&mut self, _: UiPanelConfig) {}
        fn end_panel(&mut self) {}
        fn begin_scroll_area(&mut self, _: UiScrollAreaConfig) {
            self.0.borrow_mut().scroll_begins += 1;
        }
        fn end_scroll_area(&mut self) {}
        fn begin_overlay_drawer(&mut self, _: UiOverlayDrawerConfig) {}
        fn end_overlay_drawer(&mut self) {}
        fn spacer(&mut self) {}
        fn flex_spacer(&mut self) {
            self.0.borrow_mut().flex_spacers += 1;
        }
        fn separator(&mut self) {}
        fn palette(&mut self) -> UiPalette {
            DARK_PALETTE
        }
        fn content_width(&mut self) -> f32 {
            1000.0
        }
        fn set_clipboard_text(&mut self, _: &str) -> bool {
            false
        }
        fn key_modifiers(&mut self) -> u32 {
            0
        }
        fn request_file_picker(&mut self, _: &str) -> u64 {
            0
        }
        unsafe fn poll_file_picker(&mut self, _: u64, _: *mut u8, _: u64) -> UiFilePickerResult {
            UiFilePickerResult::default()
        }
        fn push_id(&mut self, _: &str) {}
        fn push_id_index(&mut self, _: &str, _: u32) {}
        fn pop_id(&mut self) {}
        fn button_named(&mut self, _: &str, _: &str) -> UiSignal {
            UiSignal::default()
        }
        fn button_toggle_named(&mut self, _: &str, _: &str, _: bool) -> UiSignal {
            UiSignal::default()
        }
    }

    impl UiCanvasHost for RecordingCanvas {
        fn begin_canvas(&mut self, id: &str, config: UiCanvasConfig) -> UiCanvasInput {
            self.0.borrow_mut().canvas_ids.push(id.to_owned());
            UiCanvasInput {
                width: config.width,
                height: config.height,
                ..UiCanvasInput::default()
            }
        }
        fn end_canvas(&mut self) {}
        fn fill_rect(&mut self, rect: UiRect, _: u32) {
            self.0.borrow_mut().fill_rects.push((rect.w, rect.h));
        }
        fn stroke_rect(&mut self, _: UiRect, _: UiStroke) {}
        fn hline(&mut self, _: UiAxisLine) {
            self.0.borrow_mut().hlines += 1;
        }
        fn vline(&mut self, _: UiAxisLine) {
            self.0.borrow_mut().vlines += 1;
        }
        unsafe fn polyline(&mut self, points: *const UiPoint, len: u32, _: UiStroke) {
            let pts = if points.is_null() || len == 0 {
                Vec::new()
            } else {
                // SAFETY: caller guarantees `points` points to `len` initialized `UiPoint` items.
                unsafe { std::slice::from_raw_parts(points, len as usize) }
                    .iter()
                    .map(|p| (p.x, p.y))
                    .collect()
            };
            self.0.borrow_mut().polylines.push(pts);
        }
        unsafe fn blit_rgba(&mut self, _: UiRgbaImageDesc, _: *const u8, _: u32) {}
        unsafe fn blit_rgba_at(
            &mut self,
            _: UiRgbaImageDesc,
            _: f32,
            _: f32,
            _: *const u8,
            _: u32,
        ) {
        }
    }

    struct RecordingHost {
        core: UiCore,
        canvas: UiCanvas,
        fallback_get: RvGetService,
        fallback_ctx: *mut c_void,
    }

    /// # Safety
    /// `host` must be non-null and point to a live, aligned [`RecordingHost`] whose `fallback_get`
    /// and `fallback_ctx` remain valid for the call, and `name` must be non-null and point to a
    /// valid NUL-terminated C string.
    unsafe extern "C" fn lookup_recording(host: *mut c_void, name: *const c_char) -> *const c_void {
        // SAFETY: `host` points to `RecordingHost` and `name` is a NUL-terminated C string.
        let (rec, requested) = unsafe { (&*host.cast::<RecordingHost>(), CStr::from_ptr(name)) };
        if requested == <UiCore as ServiceVtable>::SERVICE_NAME {
            std::ptr::from_ref(&rec.core).cast()
        } else if requested == <UiCanvas as ServiceVtable>::SERVICE_NAME {
            std::ptr::from_ref(&rec.canvas).cast()
        } else {
            // SAFETY: delegates other service lookups to the live `HostServices`.
            unsafe { (rec.fallback_get)(rec.fallback_ctx, name) }
        }
    }

    #[test]
    fn scopes_plugin_view_acquires_all_ui_services() {
        let host = HostServices::new();
        let view = host.with_get_service(|get_service, ptr| {
            // SAFETY: `get_service` and `ptr` stay valid until `host` is dropped.
            let services = unsafe { Services::new(Some(get_service), ptr) };
            ScopesPluginView::create(&services)
        });
        assert!(view.is_some());
    }

    #[test]
    fn scopes_plugin_view_requests_viz_and_renders_empty_and_populated_frames() {
        let host = HostServices::new();
        let log = Rc::new(RefCell::new(RecordedDraw::default()));
        let mut core_adapter = UiCoreAdapter::new(RecordingCore(Rc::clone(&log)), NoopPolicy);
        let mut canvas_adapter = UiCanvasAdapter::new(RecordingCanvas(Rc::clone(&log)), NoopPolicy);

        host.with_get_service(|fallback_get, fallback_ctx| {
            // SAFETY: adapters live for the entire closure.
            let mut rec = unsafe {
                RecordingHost {
                    core: UiCoreAdapter::vtable_from_ptr(&raw mut core_adapter),
                    canvas: UiCanvasAdapter::vtable_from_ptr(&raw mut canvas_adapter),
                    fallback_get,
                    fallback_ctx,
                }
            };
            let owner = NonZeroU64::new(2).unwrap_or(NonZeroU64::MIN);
            // SAFETY: `rec` and `host` stay live until `view` drops.
            let services =
                unsafe { Services::with_owner(Some(lookup_recording), (&raw mut rec).cast(), owner) };
            let Some(mut view) = ScopesPluginView::create(&services) else {
                panic!("ScopesPluginView::create returned None");
            };

            let mut session = SessionBridge::new();

            // Frame 1: no VizFrame published yet -> empty state + RequestViz sent.
            // SAFETY: `view` was created with `owner` against live `rec`/`host`.
            unsafe { session.run_view(&mut view, owner) };
            assert!(session.viz_demanded());
            {
                let drawn = log.borrow();
                assert!(
                    drawn
                        .texts
                        .iter()
                        .any(|t| t == "Waiting for audio scopes...")
                );
                assert_eq!(drawn.polylines.len(), 0);
            }

            // Frame 2: publish 6 channels; default (0 = unlimited) should render all 6.
            let mut traces = Vec::with_capacity(6);
            let mut names = Vec::with_capacity(6);
            let mut peaks = Vec::with_capacity(6);
            for i in 0..6 {
                let mut tr = ScopeTrace::new(4);
                tr.fill(&[0.2, -0.4, 0.6, -0.1]);
                traces.push(tr);
                names.push(format!("CH{}", i + 1));
                peaks.push(if i == 0 { 0.75 } else { 0.0 });
            }
            let frame = SharedAudioFrame {
                status: WorkerStatus::Playing,
                has_viz_snapshot: true,
                traces,
                channel_names: names,
                peaks,
                ..SharedAudioFrame::default()
            };
            assert!(session.sync_for_demand(&frame));
            *log.borrow_mut() = RecordedDraw::default();

            // SAFETY: `view` was created with `owner` against live `rec`/`host`.
            unsafe { session.run_view(&mut view, owner) };
            assert!(session.viz_demanded());
            let drawn = log.borrow();
            let lens: Vec<usize> = drawn.polylines.iter().map(Vec::len).collect();
            assert_eq!(lens, vec![4, 4, 4, 4, 4, 4]);
            assert!(drawn.texts.iter().any(|t| t == "VOICE 1"));
            assert!(drawn.texts.iter().any(|t| t == "VOICE 6"));
            assert!(drawn.texts.iter().any(|t| t == "CH1"));
            assert!(drawn.texts.iter().any(|t| t == "CH6"));
            assert!(drawn.texts.iter().any(|t| t == "PEAK  75%"));
            assert!(drawn.texts.iter().any(|t| t == "PEAK   0%"));
            // Only voice 0 has peak > 0.01, so 6 background tracks + 1 lit bar = 7 rects.
            assert_eq!(drawn.fill_rects.len(), 7);
            assert_eq!(drawn.canvas_ids.len(), 12);
            assert_eq!(drawn.hlines, 6 * (DEFAULT_GRID_DIVISIONS as usize - 1));
            assert_eq!(drawn.vlines, 6 * (DEFAULT_GRID_DIVISIONS as usize - 1));
            // 6 headers + 6 footers + 2 trailing placeholders in row 2 of 4 columns.
            assert_eq!(drawn.flex_spacers, 14);
        });
    }

    #[test]
    fn scopes_plugin_view_sanitizes_samples_peaks_flatlines_and_empty_names() {
        use retrovert_messages::VizFrame;

        let host = HostServices::new();
        let log = Rc::new(RefCell::new(RecordedDraw::default()));
        let mut core_adapter = UiCoreAdapter::new(RecordingCore(Rc::clone(&log)), NoopPolicy);
        let mut canvas_adapter = UiCanvasAdapter::new(RecordingCanvas(Rc::clone(&log)), NoopPolicy);

        host.with_get_service(|fallback_get, fallback_ctx| {
            // SAFETY: adapters live for the entire closure.
            let mut rec = unsafe {
                RecordingHost {
                    core: UiCoreAdapter::vtable_from_ptr(&raw mut core_adapter),
                    canvas: UiCanvasAdapter::vtable_from_ptr(&raw mut canvas_adapter),
                    fallback_get,
                    fallback_ctx,
                }
            };
            let owner = NonZeroU64::new(3).unwrap_or(NonZeroU64::MIN);
            // SAFETY: `rec` and `host` stay live until `view` drops.
            let services =
                unsafe { Services::with_owner(Some(lookup_recording), (&raw mut rec).cast(), owner) };
            let Some(mut view) = ScopesPluginView::create(&services) else {
                panic!("ScopesPluginView::create returned None");
            };
            let mut session = SessionBridge::new();

            // 0-channel VizFrame renders empty state.
            session.publish::<VizFrame>(|b| {
                VizFrame::write(b).channels(0, |_, _| {});
            });
            // SAFETY: `view` was created with `owner` against live `rec`/`host`.
            unsafe { session.run_view(&mut view, owner) };
            assert!(
                log.borrow()
                    .texts
                    .iter()
                    .any(|t| t == "Waiting for audio scopes...")
            );

            // Channel 0: < 2 samples -> flatline via hline; Channel 1: non-finite/out-of-range.
            *log.borrow_mut() = RecordedDraw::default();
            session.publish::<VizFrame>(|b| {
                VizFrame::write(b).channels(2, |idx, mut ch| {
                    if idx == 0 {
                        ch.name("").peak(f32::NAN).samples(&[0.5]);
                    } else {
                        ch.name("BAD").peak(2.5).samples(&[f32::NAN, 3.0, -4.0]);
                    }
                });
            });
            // SAFETY: `view` was created with `owner` against live `rec`/`host`.
            unsafe { session.run_view(&mut view, owner) };
            let drawn = log.borrow();
            assert_eq!(drawn.polylines.len(), 1);
            let expected_h = estimate_canvas_height(DEFAULT_SCOPES_ROW_HEIGHT, 12.0, 8.0, true);
            for &(x, y) in &drawn.polylines[0] {
                assert!(x.is_finite() && (0.0..=FALLBACK_SCOPE_W).contains(&x));
                assert!(y.is_finite() && (0.0..=expected_h).contains(&y));
            }
            // 2 cards * 3 grid hlines + 1 flatline hline for channel 0.
            assert_eq!(drawn.hlines, 2 * (DEFAULT_GRID_DIVISIONS as usize - 1) + 1);
            assert!(drawn.texts.iter().any(|t| t == "PEAK   0%"));
            assert!(drawn.texts.iter().any(|t| t == "PEAK 100%"));
            // Empty name on channel 0 must not push an empty text label.
            assert!(!drawn.texts.iter().any(String::is_empty));
            // 2 background tracks + 1 lit bar (NaN peak suppressed).
            assert_eq!(drawn.fill_rects.len(), 3);
        });
    }

    #[test]
    fn scopes_plugin_view_reacts_to_global_settings_updates() {
        use settings_store::{Layer, SettingKey, SettingValue};

        let host = HostServices::new();
        let store = host.settings_store();
        let log = Rc::new(RefCell::new(RecordedDraw::default()));
        let mut core_adapter = UiCoreAdapter::new(RecordingCore(Rc::clone(&log)), NoopPolicy);
        let mut canvas_adapter = UiCanvasAdapter::new(RecordingCanvas(Rc::clone(&log)), NoopPolicy);

        host.with_get_service(|fallback_get, fallback_ctx| {
            // SAFETY: adapters live for the entire closure.
            let mut rec = unsafe {
                RecordingHost {
                    core: UiCoreAdapter::vtable_from_ptr(&raw mut core_adapter),
                    canvas: UiCanvasAdapter::vtable_from_ptr(&raw mut canvas_adapter),
                    fallback_get,
                    fallback_ctx,
                }
            };
            let owner = NonZeroU64::new(4).unwrap_or(NonZeroU64::MIN);
            // SAFETY: `rec` and `host` stay live until `view` drops.
            let services =
                unsafe { Services::with_owner(Some(lookup_recording), (&raw mut rec).cast(), owner) };
            let Some(mut view) = ScopesPluginView::create(&services) else {
                panic!("ScopesPluginView::create returned None");
            };

            // Settings module was registered globally by `create`.
            assert!(store.borrow().module_view(SCOPES_SETTINGS_MODULE).is_some());

            // Update settings from the global store: 2 voices, no grid, hide peaks.
            {
                let mut s = store.borrow_mut();
                assert_eq!(
                    s.set_at(
                        SettingKey::new(SCOPES_SETTINGS_MODULE, SETTING_MAX_VOICES),
                        Layer::Global,
                        &SettingValue::Int {
                            value: 2,
                            range: None,
                        },
                    ),
                    Ok(())
                );
                assert_eq!(
                    s.set_at(
                        SettingKey::new(SCOPES_SETTINGS_MODULE, SETTING_GRID_DIVISIONS),
                        Layer::Global,
                        &SettingValue::Int {
                            value: 0,
                            range: None,
                        },
                    ),
                    Ok(())
                );
                assert_eq!(
                    s.set_at(
                        SettingKey::new(SCOPES_SETTINGS_MODULE, SETTING_SHOW_PEAKS),
                        Layer::Global,
                        &SettingValue::Bool(false),
                    ),
                    Ok(())
                );
            }

            let mut session = SessionBridge::new();
            // SAFETY: `view` was created with `owner` against live `rec`/`host`.
            unsafe { session.notify_settings_updated(&mut view, owner) };

            session.publish::<VizFrame>(|b| {
                VizFrame::write(b).channels(4, |idx, mut ch| {
                    let name = format!("CH{}", idx + 1);
                    ch.name(&name).peak(0.5).samples(&[0.1, -0.1, 0.2]);
                });
            });
            // SAFETY: `view` was created with `owner` against live `rec`/`host`.
            unsafe { session.run_view(&mut view, owner) };

            let drawn = log.borrow();
            assert_eq!(drawn.polylines.len(), 2);
            assert_eq!(drawn.hlines, 0);
            assert_eq!(drawn.vlines, 0);
            assert_eq!(drawn.fill_rects, [] as [(f32, f32); 0]);
            assert!(!drawn.texts.iter().any(|t| t.starts_with("PEAK")));
        });
    }

    #[test]
    fn grid_layout_wraps_multi_row_and_scrolls_when_dense() {
        let single = compute_grid_layout(3, DEFAULT_SCOPES_ROW_HEIGHT);
        assert_eq!(single.rows, 1);
        assert_eq!(single.cols, 3);
        assert!(!single.scrollable);
        assert!((single.card_h - DEFAULT_SCOPES_ROW_HEIGHT).abs() < f32::EPSILON);

        let seven = compute_grid_layout(7, DEFAULT_SCOPES_ROW_HEIGHT);
        assert_eq!(seven.rows, 2);
        assert_eq!(seven.cols, SCOPES_COLUMNS);
        assert!(!seven.scrollable);
        assert!((seven.card_h - 118.0).abs() < f32::EPSILON);

        let twenty_six = compute_grid_layout(26, DEFAULT_SCOPES_ROW_HEIGHT);
        assert_eq!(twenty_six.rows, 7);
        assert_eq!(twenty_six.cols, SCOPES_COLUMNS);
        assert!(twenty_six.scrollable);
        assert!((twenty_six.card_h - MIN_MULTI_ROW_CARD_H).abs() < f32::EPSILON);

        // Single-row estimated canvas height matches measured GPU layout (~179px).
        let single_est = estimate_canvas_height(DEFAULT_SCOPES_ROW_HEIGHT, 12.0, 8.0, true);
        assert!((single_est - 179.0).abs() <= 1.0);
        // Compact multi-row canvas height stays well inside the card.
        let compact_est = estimate_canvas_height(118.0, 8.0, 4.0, true);
        assert!((compact_est - 65.0).abs() <= 1.0);
    }

    #[test]
    fn scopes_plugin_view_renders_all_26_channels_in_scrollable_grid() {
        let host = HostServices::new();
        let log = Rc::new(RefCell::new(RecordedDraw::default()));
        let mut core_adapter = UiCoreAdapter::new(RecordingCore(Rc::clone(&log)), NoopPolicy);
        let mut canvas_adapter = UiCanvasAdapter::new(RecordingCanvas(Rc::clone(&log)), NoopPolicy);

        host.with_get_service(|fallback_get, fallback_ctx| {
            // SAFETY: adapters live for the entire closure.
            let mut rec = unsafe {
                RecordingHost {
                    core: UiCoreAdapter::vtable_from_ptr(&raw mut core_adapter),
                    canvas: UiCanvasAdapter::vtable_from_ptr(&raw mut canvas_adapter),
                    fallback_get,
                    fallback_ctx,
                }
            };
            let owner = NonZeroU64::new(5).unwrap_or(NonZeroU64::MIN);
            // SAFETY: `rec` and `host` stay live until `view` drops.
            let services =
                unsafe { Services::with_owner(Some(lookup_recording), (&raw mut rec).cast(), owner) };
            let Some(mut view) = ScopesPluginView::create(&services) else {
                panic!("ScopesPluginView::create returned None");
            };
            let mut session = SessionBridge::new();
            session.publish::<VizFrame>(|b| {
                VizFrame::write(b).channels(26, |idx, mut ch| {
                    let name = format!("Ch {}", idx + 1);
                    ch.name(&name).peak(0.25).samples(&[0.0, 0.5, -0.5]);
                });
            });
            // SAFETY: `view` was created with `owner` against live `rec`/`host`.
            unsafe { session.run_view(&mut view, owner) };

            let drawn = log.borrow();
            assert_eq!(drawn.scroll_begins, 1);
            assert_eq!(drawn.polylines.len(), 26);
            assert!(drawn.texts.iter().any(|t| t == "VOICE 1"));
            assert!(drawn.texts.iter().any(|t| t == "VOICE 26"));
            // 26 headers + 26 footers + 2 trailing placeholders in row 7 of 4 columns.
            assert_eq!(drawn.flex_spacers, 54);
        });
    }

    #[test]
    fn scopes_plugin_view_channel_strip_renders_visible_slice_and_requests_viz() {
        let host = HostServices::new();
        let log = Rc::new(RefCell::new(RecordedDraw::default()));
        let mut core_adapter = UiCoreAdapter::new(RecordingCore(Rc::clone(&log)), NoopPolicy);
        let mut canvas_adapter = UiCanvasAdapter::new(RecordingCanvas(Rc::clone(&log)), NoopPolicy);

        host.with_get_service(|fallback_get, fallback_ctx| {
            // SAFETY: adapters live for the entire closure.
            let mut rec = unsafe {
                RecordingHost {
                    core: UiCoreAdapter::vtable_from_ptr(&raw mut core_adapter),
                    canvas: UiCanvasAdapter::vtable_from_ptr(&raw mut canvas_adapter),
                    fallback_get,
                    fallback_ctx,
                }
            };
            let owner = NonZeroU64::new(6).unwrap_or(NonZeroU64::MIN);
            // SAFETY: `rec` and `host` stay live until `view` drops.
            let services =
                unsafe { Services::with_owner(Some(lookup_recording), (&raw mut rec).cast(), owner) };
            let Some(mut view) = ScopesPluginView::create(&services) else {
                panic!("ScopesPluginView::create returned None");
            };
            view.set_layout_mode(ScopesLayoutMode::ChannelStrip(ChannelStripSpec {
                gutter_width: 52.0,
                channel_width: 150.0,
                channel_gap: 6.0,
                first_channel: 4,
                visible_channels: 4,
                total_channels: 10,
                strip_height: 96.0,
            }));

            let mut session = SessionBridge::new();
            session.publish::<VizFrame>(|b| {
                VizFrame::write(b).channels(6, |idx, mut ch| {
                    let name = format!("Voice {}", idx + 1);
                    ch.name(&name).peak(0.6).samples(&[0.0, 0.4, -0.4]);
                });
            });
            // SAFETY: `view` was created with `owner` against live `rec`/`host`.
            unsafe { session.run_view(&mut view, owner) };

            assert!(session.viz_demanded());
            let drawn = log.borrow();
            assert_eq!(drawn.scroll_begins, 0);
            // Channels 4..8 are rendered: 4 and 5 have polylines, 6 and 7 draw flat traces.
            assert_eq!(drawn.polylines.len(), 2);
            assert!(drawn.texts.iter().any(|t| t == "CH"));
            assert!(drawn.texts.iter().any(|t| t == "CH 05"));
            assert!(drawn.texts.iter().any(|t| t == "CH 08"));
            assert!(!drawn.texts.iter().any(|t| t == "CH 04"));
            assert!(!drawn.texts.iter().any(|t| t == "CH 09"));
            assert!(drawn.canvas_ids.iter().any(|id| id == "tracker_scope_4"));
            assert!(drawn.canvas_ids.iter().any(|id| id == "tracker_scope_7"));
        });
    }

    #[test]
    fn scopes_plugin_view_filters_master_channel_for_grid_and_channel_strip() {
        let host = HostServices::new();
        let log = Rc::new(RefCell::new(RecordedDraw::default()));
        let mut core_adapter = UiCoreAdapter::new(RecordingCore(Rc::clone(&log)), NoopPolicy);
        let mut canvas_adapter = UiCanvasAdapter::new(RecordingCanvas(Rc::clone(&log)), NoopPolicy);

        host.with_get_service(|fallback_get, fallback_ctx| {
            // SAFETY: adapters live for the entire closure.
            let mut rec = unsafe {
                RecordingHost {
                    core: UiCoreAdapter::vtable_from_ptr(&raw mut core_adapter),
                    canvas: UiCanvasAdapter::vtable_from_ptr(&raw mut canvas_adapter),
                    fallback_get,
                    fallback_ctx,
                }
            };
            let owner = NonZeroU64::new(7).unwrap_or(NonZeroU64::MIN);
            // SAFETY: `rec` and `host` stay live until `view` drops.
            let services =
                unsafe { Services::with_owner(Some(lookup_recording), (&raw mut rec).cast(), owner) };
            let Some(mut view) = ScopesPluginView::create(&services) else {
                panic!("ScopesPluginView::create returned None");
            };

            let names = ["Master", "Ch 1", "Ch 2", "Ch 3", "Ch 4"];
            let mut session = SessionBridge::new();
            session.publish::<VizFrame>(|b| {
                VizFrame::write(b).channels(names.len(), |idx, mut ch| {
                    ch.name(names[idx]).peak(0.5).samples(&[0.0, 0.25, -0.25]);
                });
            });

            // Grid mode: Master excluded -> 4 voice cards in 1 row (no scroll, no Master label).
            // SAFETY: `view` was created with `owner` against live `rec`/`host`.
            unsafe { session.run_view(&mut view, owner) };
            {
                let drawn = log.borrow();
                assert_eq!(drawn.polylines.len(), 4);
                assert!(!drawn.texts.iter().any(|t| t == "Master"));
                assert!(drawn.texts.iter().any(|t| t == "Ch 1"));
                assert!(drawn.texts.iter().any(|t| t == "Ch 4"));
            }

            // ChannelStrip mode: CH 01 aligns with Ch 1 (not Master).
            log.borrow_mut().texts.clear();
            log.borrow_mut().polylines.clear();
            view.set_layout_mode(ScopesLayoutMode::ChannelStrip(ChannelStripSpec {
                gutter_width: 52.0,
                channel_width: 150.0,
                channel_gap: 6.0,
                first_channel: 0,
                visible_channels: 4,
                total_channels: 4,
                strip_height: 96.0,
            }));
            // SAFETY: `view` was created with `owner` against live `rec`/`host`.
            unsafe { session.run_view(&mut view, owner) };
            {
                let drawn = log.borrow();
                assert_eq!(drawn.polylines.len(), 4);
                assert!(!drawn.texts.iter().any(|t| t == "Master"));
                assert!(drawn.texts.iter().any(|t| t == "Ch 1"));
                assert!(drawn.texts.iter().any(|t| t == "Ch 4"));
            }

            // Helper agrees on voice indices and falls back when only Master exists.
            let channel_labels: Vec<String> = names.iter().map(|s| (*s).to_owned()).collect();
            assert_eq!(
                crate::model::select_voice_scope_indices(&channel_labels),
                vec![1, 2, 3, 4]
            );
            let master_only = vec!["Master".to_owned()];
            assert_eq!(
                crate::model::select_voice_scope_indices(&master_only),
                vec![0]
            );
        });
    }
}
