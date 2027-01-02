use flowi::{
    BorderWidthConfig, Color, CornerRadius, Image, Item, ItemFlags, LayoutAlignmentX,
    LayoutAlignmentY, LayoutBorder, LayoutChildAlignment, LayoutConfig, LayoutDirection,
    LayoutPadding, LayoutSizing, Painter, PainterImage, UiInput, element_state, fit, fixed, grow,
};

use crate::assets::CoverAssets;
use crate::font::UiFonts;
use crate::model::{NowPlayingLayout, RepeatMode, ThemeKind, UiCommand, UiSnapshot, format_time};
use crate::player_session::{CatalogPhase, CatalogStatus};
use crate::theme::Palette;
use crate::views::{
    PillStyle, clickable_pill, container, container_auto, spacer_grow, text_tracked, text_ui,
    toggle_pill_colors,
};

pub fn draw_top_bar(
    catalog: &CatalogStatus,
    settings_open: bool,
    p: &Palette,
    fonts: &UiFonts,
    commands: &mut Vec<UiCommand>,
) {
    container_auto(
        LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(44.0),
            },
            padding: LayoutPadding {
                left: 16,
                right: 16,
                top: 0,
                bottom: 0,
            },
            child_alignment: LayoutChildAlignment {
                x: LayoutAlignmentX::Left,
                y: LayoutAlignmentY::Center,
            },
            color: p.topbar,
            border: LayoutBorder::solid(
                p.border_subtle,
                BorderWidthConfig {
                    bottom: 1,
                    ..BorderWidthConfig::NONE
                },
            ),
            ..LayoutConfig::default()
        },
        || {
            text_tracked("RETROVERT", fonts.mono, 15, p.accent, 2);

            spacer_grow();

            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::LeftToRight,
                    sizing: LayoutSizing {
                        width: fit!(),
                        height: grow!(),
                    },
                    child_gap: 24,
                    child_alignment: LayoutChildAlignment {
                        x: LayoutAlignmentX::Center,
                        y: LayoutAlignmentY::Center,
                    },
                    ..LayoutConfig::default()
                },
                || {
                    draw_nav_tab("NOW PLAYING", true, p, fonts);
                    draw_nav_tab("TRACKER", false, p, fonts);
                    draw_nav_tab("BROWSE", false, p, fonts);
                    draw_nav_tab("INSTRUMENTS", false, p, fonts);
                    draw_nav_tab("SCOPES", false, p, fonts);
                },
            );

            spacer_grow();

            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::LeftToRight,
                    sizing: LayoutSizing {
                        width: fit!(),
                        height: fit!(),
                    },
                    child_gap: 8,
                    child_alignment: LayoutChildAlignment::CENTER,
                    ..LayoutConfig::default()
                },
                || {
                    draw_catalog_pill(catalog, p, fonts, commands);
                    draw_settings_pill(settings_open, p, fonts, commands);

                    if clickable_pill(
                        "top_open_file",
                        "Open File",
                        PillStyle {
                            font: fonts.ui,
                            font_size: 12,
                            bg: p.card_elevated,
                            border: p.border_strong,
                            text_color: p.text_primary,
                            pad_h: 12,
                            pad_v: 6,
                            radius: 5.0,
                        },
                    ) {
                        commands.push(UiCommand::OpenFile);
                    }
                },
            );
        },
    );
}

fn draw_settings_pill(
    settings_open: bool,
    p: &Palette,
    fonts: &UiFonts,
    commands: &mut Vec<UiCommand>,
) {
    let (bg, border, text_color) = toggle_pill_colors(
        settings_open,
        p,
        p.card_elevated,
        p.border_strong,
        p.text_primary,
    );
    if clickable_pill(
        "top_settings",
        if settings_open { "Back" } else { "Settings" },
        PillStyle {
            font: fonts.ui,
            font_size: 12,
            bg,
            border,
            text_color,
            pad_h: 12,
            pad_v: 6,
            radius: 5.0,
        },
    ) {
        commands.push(UiCommand::ToggleSettings);
    }
}

fn draw_catalog_pill(
    catalog: &CatalogStatus,
    p: &Palette,
    fonts: &UiFonts,
    commands: &mut Vec<UiCommand>,
) {
    let (label, border, text_color) = if catalog.store_enabled {
        match catalog.phase {
            CatalogPhase::Checking => ("Plugins: Checking...".to_owned(), p.accent, p.text_primary),
            CatalogPhase::Applying => (
                format!(
                    "Plugins: Syncing {:.0}%",
                    (catalog.progress * 100.0).clamp(0.0, 100.0)
                ),
                p.accent,
                p.text_primary,
            ),
            CatalogPhase::Idle => {
                if catalog.pending_generation.is_some() {
                    ("Plugins: Update ready".to_owned(), p.accent, p.accent)
                } else if catalog.last_error.is_some() && catalog.active_generation.is_none() {
                    ("Plugins: Offline".to_owned(), p.border_subtle, p.text_muted)
                } else if catalog.active_generation.is_some() {
                    (
                        "Plugins: Store".to_owned(),
                        p.border_subtle,
                        p.text_secondary,
                    )
                } else {
                    (
                        "Plugins: Syncing...".to_owned(),
                        p.border_subtle,
                        p.text_muted,
                    )
                }
            }
        }
    } else {
        (
            format!("Plugins: Local ({})", catalog.loaded_plugins),
            p.border_subtle,
            p.text_muted,
        )
    };

    if clickable_pill(
        "top_plugin_catalog",
        &label,
        PillStyle {
            font: fonts.mono,
            font_size: 11,
            bg: p.card,
            border,
            text_color,
            pad_h: 10,
            pad_v: 6,
            radius: 5.0,
        },
    ) && catalog.store_enabled
    {
        commands.push(UiCommand::CheckPluginUpdates);
    }
}

fn draw_nav_tab(label: &str, active: bool, p: &Palette, fonts: &UiFonts) {
    let color = if active { p.text_primary } else { p.text_muted };
    let border = if active {
        LayoutBorder::solid(
            p.accent,
            BorderWidthConfig {
                bottom: 2,
                ..BorderWidthConfig::NONE
            },
        )
    } else {
        LayoutBorder::NONE
    };
    container_auto(
        LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: fit!(),
                height: grow!(),
            },
            padding: LayoutPadding {
                left: 2,
                right: 2,
                top: 0,
                bottom: 0,
            },
            child_alignment: LayoutChildAlignment::CENTER,
            border,
            ..LayoutConfig::default()
        },
        || {
            text_tracked(label, fonts.mono, 11, color, 1);
        },
    );
}

#[allow(clippy::too_many_lines)]
pub fn draw_sub_bar(
    snap: &UiSnapshot,
    p: &Palette,
    fonts: &UiFonts,
    commands: &mut Vec<UiCommand>,
) {
    container_auto(
        LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(38.0),
            },
            padding: LayoutPadding {
                left: 16,
                right: 16,
                top: 0,
                bottom: 0,
            },
            child_gap: 14,
            child_alignment: LayoutChildAlignment {
                x: LayoutAlignmentX::Left,
                y: LayoutAlignmentY::Center,
            },
            color: p.subbar,
            border: LayoutBorder::solid(
                p.border_subtle,
                BorderWidthConfig {
                    bottom: 1,
                    ..BorderWidthConfig::NONE
                },
            ),
            ..LayoutConfig::default()
        },
        || {
            text_ui("< Back to library", fonts.ui, 12, p.text_secondary);
            text_tracked("LAYOUT", fonts.mono, 10, p.text_muted, 1);

            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::LeftToRight,
                    sizing: LayoutSizing {
                        width: fit!(),
                        height: fit!(),
                    },
                    padding: LayoutPadding::from(2),
                    child_gap: 2,
                    color: p.card,
                    radius: CornerRadius::uniform(6.0),
                    border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
                    ..LayoutConfig::default()
                },
                || {
                    let layouts = [
                        ("layout_stage", "Stage", NowPlayingLayout::Stage),
                        ("layout_wide", "Widescreen", NowPlayingLayout::Widescreen),
                        ("layout_cockpit", "Cockpit", NowPlayingLayout::Cockpit),
                        ("layout_sleeve", "Sleeve", NowPlayingLayout::Sleeve),
                    ];
                    for (id, label, kind) in layouts {
                        let active = snap.layout == kind;
                        let (bg, border, fg) = if active {
                            (p.accent_soft, p.accent, p.accent)
                        } else {
                            (Color::TRANSPARENT, Color::TRANSPARENT, p.text_muted)
                        };
                        if clickable_pill(
                            id,
                            label,
                            PillStyle {
                                font: fonts.ui,
                                font_size: 11,
                                bg,
                                border,
                                text_color: fg,
                                pad_h: 9,
                                pad_v: 4,
                                radius: 4.0,
                            },
                        ) {
                            commands.push(UiCommand::SetLayout(kind));
                        }
                    }
                },
            );

            spacer_grow();

            if let Some(msg) = &snap.status_message {
                text_ui(msg, fonts.mono, 10, p.loop_marker);
            }

            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::LeftToRight,
                    sizing: LayoutSizing {
                        width: fit!(),
                        height: fit!(),
                    },
                    padding: LayoutPadding::from(2),
                    child_gap: 2,
                    color: p.card,
                    radius: CornerRadius::uniform(6.0),
                    border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
                    ..LayoutConfig::default()
                },
                || {
                    let themes = [
                        ("theme_modern", "Modern", ThemeKind::Modern),
                        ("theme_amber", "Retro Amber", ThemeKind::RetroAmber),
                        ("theme_ft2", "Retro FT2", ThemeKind::RetroFt2),
                    ];
                    for (id, label, kind) in themes {
                        let active = snap.theme == kind;
                        let (bg, border, fg) = if active {
                            (p.accent_soft, p.accent, p.accent)
                        } else {
                            (Color::TRANSPARENT, Color::TRANSPARENT, p.text_muted)
                        };
                        if clickable_pill(
                            id,
                            label,
                            PillStyle {
                                font: fonts.ui,
                                font_size: 11,
                                bg,
                                border,
                                text_color: fg,
                                pad_h: 9,
                                pad_v: 4,
                                radius: 4.0,
                            },
                        ) {
                            commands.push(UiCommand::SetTheme(kind));
                        }
                    }
                },
            );

            let _ = clickable_pill(
                "sub_tracker_btn",
                "Tracker",
                PillStyle {
                    font: fonts.ui,
                    font_size: 11,
                    bg: p.card_elevated,
                    border: p.border_subtle,
                    text_color: p.text_secondary,
                    pad_h: 10,
                    pad_v: 5,
                    radius: 5.0,
                },
            );
        },
    );
}

#[allow(clippy::too_many_lines)]
pub fn draw_transport_bar(
    snap: &UiSnapshot,
    p: &Palette,
    fonts: &UiFonts,
    assets: &CoverAssets,
    commands: &mut Vec<UiCommand>,
) {
    let Some(track) = snap.active_track() else {
        return;
    };

    container_auto(
        LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(68.0),
            },
            padding: LayoutPadding {
                left: 16,
                right: 16,
                top: 8,
                bottom: 8,
            },
            child_gap: 16,
            child_alignment: LayoutChildAlignment {
                x: LayoutAlignmentX::Left,
                y: LayoutAlignmentY::Center,
            },
            color: p.topbar,
            border: LayoutBorder::solid(
                p.border_subtle,
                BorderWidthConfig {
                    top: 1,
                    ..BorderWidthConfig::NONE
                },
            ),
            ..LayoutConfig::default()
        },
        || {
            // Left: mini cover + track metadata + favorite toggle
            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::LeftToRight,
                    sizing: LayoutSizing {
                        width: fixed!(290.0),
                        height: grow!(),
                    },
                    child_gap: 10,
                    child_alignment: LayoutChildAlignment {
                        x: LayoutAlignmentX::Left,
                        y: LayoutAlignmentY::Center,
                    },
                    ..LayoutConfig::default()
                },
                || {
                    let cover = assets.get(track.cover);
                    container(
                        "transport_cover",
                        LayoutConfig {
                            sizing: LayoutSizing {
                                width: fixed!(40.0),
                                height: fixed!(40.0),
                            },
                            color: p.card_elevated,
                            radius: CornerRadius::uniform(4.0),
                            border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
                            ..LayoutConfig::default()
                        },
                        || {
                            if Image::is_ready(cover) {
                                let _ = Painter::image(PainterImage {
                                    x: 0.0,
                                    y: 0.0,
                                    w: 40.0,
                                    h: 40.0,
                                    image: cover,
                                    ..PainterImage::default()
                                });
                            }
                        },
                    );

                    container_auto(
                        LayoutConfig {
                            direction: LayoutDirection::TopToBottom,
                            sizing: LayoutSizing {
                                width: grow!(),
                                height: fit!(),
                            },
                            child_gap: 2,
                            ..LayoutConfig::default()
                        },
                        || {
                            text_ui(&track.title, fonts.ui, 13, p.text_primary);
                            let sub = format!(
                                "{} · {} · {}",
                                track.artist,
                                track.format_ext.trim_start_matches('.'),
                                track.sound_chip
                            );
                            text_ui(&sub, fonts.mono, 10, p.text_secondary);
                        },
                    );

                    let fav_color = if snap.favorite {
                        p.accent
                    } else {
                        p.text_muted
                    };
                    if clickable_pill(
                        "transport_fav",
                        "<3",
                        PillStyle {
                            font: fonts.mono,
                            font_size: 11,
                            bg: Color::TRANSPARENT,
                            border: Color::TRANSPARENT,
                            text_color: fav_color,
                            pad_h: 6,
                            pad_v: 4,
                            radius: 4.0,
                        },
                    ) {
                        commands.push(UiCommand::ToggleFavorite);
                    }
                },
            );

            // Center: transport buttons + scrubber
            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::TopToBottom,
                    sizing: LayoutSizing {
                        width: grow!(),
                        height: grow!(),
                    },
                    child_gap: 4,
                    child_alignment: LayoutChildAlignment {
                        x: LayoutAlignmentX::Center,
                        y: LayoutAlignmentY::Center,
                    },
                    ..LayoutConfig::default()
                },
                || {
                    draw_transport_buttons(snap, p, fonts, commands);
                    draw_scrubber_row(snap, track.duration_sec, p, fonts, commands);
                },
            );

            // Right: compact subsong + DSP + volume
            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::LeftToRight,
                    sizing: LayoutSizing {
                        width: fixed!(290.0),
                        height: grow!(),
                    },
                    child_gap: 8,
                    child_alignment: LayoutChildAlignment {
                        x: LayoutAlignmentX::Right,
                        y: LayoutAlignmentY::Center,
                    },
                    ..LayoutConfig::default()
                },
                || {
                    let nav_pill = PillStyle {
                        font: fonts.mono,
                        font_size: 11,
                        bg: p.card,
                        border: p.border_subtle,
                        text_color: p.text_secondary,
                        pad_h: 6,
                        pad_v: 3,
                        radius: 4.0,
                    };
                    if clickable_pill("tr_sub_prev", "<", nav_pill) {
                        commands.push(UiCommand::StepSubsong(-1));
                    }
                    let sub_lbl = format!("{}/{}", snap.subsong, track.subsong_count.max(1));
                    text_ui(&sub_lbl, fonts.mono, 11, p.text_secondary);
                    if clickable_pill("tr_sub_next", ">", nav_pill) {
                        commands.push(UiCommand::StepSubsong(1));
                    }

                    let _ = clickable_pill(
                        "tr_dsp",
                        "DSP",
                        PillStyle {
                            font: fonts.mono,
                            font_size: 11,
                            bg: p.card_elevated,
                            border: p.border_subtle,
                            text_color: p.text_secondary,
                            pad_h: 8,
                            pad_v: 4,
                            radius: 4.0,
                        },
                    );

                    let vol_label = if snap.muted { "MUTE" } else { "VOL" };
                    if clickable_pill(
                        "tr_mute",
                        vol_label,
                        PillStyle {
                            font: fonts.mono,
                            font_size: 10,
                            bg: Color::TRANSPARENT,
                            border: Color::TRANSPARENT,
                            text_color: if snap.muted {
                                p.text_muted
                            } else {
                                p.text_secondary
                            },
                            pad_h: 4,
                            pad_v: 4,
                            radius: 4.0,
                        },
                    ) {
                        commands.push(UiCommand::ToggleMute);
                    }

                    draw_slider_bar(
                        "tr_volume_bar",
                        84.0,
                        if snap.muted { 0.0 } else { snap.volume },
                        p,
                        |ratio| commands.push(UiCommand::SetVolume(ratio)),
                    );
                },
            );
        },
    );
}

fn draw_transport_buttons(
    snap: &UiSnapshot,
    p: &Palette,
    fonts: &UiFonts,
    commands: &mut Vec<UiCommand>,
) {
    container_auto(
        LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: fit!(),
                height: fit!(),
            },
            child_gap: 10,
            child_alignment: LayoutChildAlignment::CENTER,
            ..LayoutConfig::default()
        },
        || {
            let ghost = |size, text_color, pad_h| PillStyle {
                font: fonts.mono,
                font_size: size,
                bg: Color::TRANSPARENT,
                border: Color::TRANSPARENT,
                text_color,
                pad_h,
                pad_v: 4,
                radius: 4.0,
            };

            let shuf_fg = if snap.shuffle { p.accent } else { p.text_muted };
            if clickable_pill("tr_shuffle", "SHF", ghost(10, shuf_fg, 5)) {
                commands.push(UiCommand::ToggleShuffle);
            }

            if clickable_pill("tr_prev", "|<", ghost(12, p.text_secondary, 6)) {
                commands.push(UiCommand::PrevTrack);
            }

            // Circular cyan Play / Pause button
            container(
                "tr_play_pause",
                LayoutConfig {
                    sizing: LayoutSizing {
                        width: fixed!(34.0),
                        height: fixed!(34.0),
                    },
                    child_alignment: LayoutChildAlignment::CENTER,
                    ..LayoutConfig::default()
                },
                || {
                    let sig = Item::behavior("tr_play_pause", ItemFlags::CLICKABLE);
                    if sig.clicked {
                        commands.push(UiCommand::TogglePlayPause);
                    }
                    Painter::circle(17.0, 17.0, 16.0, p.accent);
                    if snap.is_playing {
                        Painter::rect_rounded(12.0, 11.0, 3.5, 12.0, 1.0, p.accent_fg);
                        Painter::rect_rounded(18.5, 11.0, 3.5, 12.0, 1.0, p.accent_fg);
                    } else {
                        text_ui(">", fonts.mono, 15, p.accent_fg);
                    }
                },
            );

            if clickable_pill("tr_stop", "[]", ghost(11, p.text_secondary, 6)) {
                commands.push(UiCommand::Stop);
            }

            if clickable_pill("tr_next", ">|", ghost(12, p.text_secondary, 6)) {
                commands.push(UiCommand::NextTrack);
            }

            let rep_label = match snap.repeat {
                RepeatMode::Off => "RPT",
                RepeatMode::All => "ALL",
                RepeatMode::One => "ONE",
            };
            let (repeat_fill, repeat_border, repeat_text) = if snap.repeat == RepeatMode::Off {
                (Color::TRANSPARENT, Color::TRANSPARENT, p.text_muted)
            } else {
                (p.accent_soft, p.accent, p.accent)
            };
            if clickable_pill(
                "tr_repeat",
                rep_label,
                PillStyle {
                    font: fonts.mono,
                    font_size: 10,
                    bg: repeat_fill,
                    border: repeat_border,
                    text_color: repeat_text,
                    pad_h: 6,
                    pad_v: 3,
                    radius: 4.0,
                },
            ) {
                commands.push(UiCommand::CycleRepeat);
            }
        },
    );
}

fn draw_scrubber_row(
    snap: &UiSnapshot,
    duration_sec: f32,
    p: &Palette,
    fonts: &UiFonts,
    commands: &mut Vec<UiCommand>,
) {
    let ratio = if duration_sec > 0.0 {
        (snap.elapsed_sec / duration_sec).clamp(0.0, 1.0)
    } else {
        0.0
    };

    container_auto(
        LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(16.0),
            },
            child_gap: 10,
            child_alignment: LayoutChildAlignment::CENTER,
            ..LayoutConfig::default()
        },
        || {
            text_ui(
                &format_time(snap.elapsed_sec),
                fonts.mono,
                10,
                p.text_secondary,
            );

            draw_slider_bar("tr_seek_bar", 0.0, ratio, p, |r| {
                commands.push(UiCommand::SeekRatio(r));
            });

            text_ui(&format_time(duration_sec), fonts.mono, 10, p.text_muted);

            let pos = format!(
                "O{:02X}·P{:02X}·R{:02X}",
                snap.order, snap.pattern, snap.row
            );
            text_ui(&pos, fonts.mono, 10, p.text_muted);
        },
    );
}

fn draw_slider_bar(
    id: &str,
    fixed_width: f32,
    value: f32,
    p: &Palette,
    mut on_change: impl FnMut(f32),
) {
    let width = if fixed_width > 0.0 {
        fixed!(fixed_width)
    } else {
        grow!()
    };
    container(
        id,
        LayoutConfig {
            sizing: LayoutSizing {
                width,
                height: fixed!(16.0),
            },
            ..LayoutConfig::default()
        },
        || {
            let sig = Item::behavior(id, ItemFlags::CLICKABLE | ItemFlags::DRAGGABLE);
            let st = element_state(id);
            let w = if st.found && st.size.x > 1.0 {
                st.size.x
            } else if fixed_width > 0.0 {
                fixed_width
            } else {
                200.0
            };
            let h = if st.found && st.size.y > 1.0 {
                st.size.y
            } else {
                16.0
            };
            let cy = h * 0.5;
            let fill_w = (w * value.clamp(0.0, 1.0)).max(0.0);

            Painter::rect_rounded(0.0, cy - 2.0, w, 4.0, 2.0, p.border_strong);
            if fill_w > 0.5 {
                Painter::rect_rounded(0.0, cy - 2.0, fill_w, 4.0, 2.0, p.accent);
            }
            Painter::circle(fill_w.clamp(4.0, (w - 4.0).max(4.0)), cy, 4.5, p.accent);

            if (sig.clicked || st.active) && st.found && st.size.x > 1.0 {
                let mouse = UiInput::mouse_position(id);
                let next = (mouse.x / st.size.x).clamp(0.0, 1.0);
                on_change(next);
            }
        },
    );
}
