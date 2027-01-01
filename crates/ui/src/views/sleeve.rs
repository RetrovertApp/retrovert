use flowi::{
    BorderWidthConfig, Color, CornerRadius, Image, Item, ItemFlags, LayoutAlignmentX,
    LayoutAlignmentY, LayoutBorder, LayoutChildAlignment, LayoutConfig, LayoutDirection,
    LayoutPadding, LayoutSizing, Painter, PainterImage, Scroll, ScrollAreaConfig, UiInput,
    element_state, fit, fixed, grow,
};

use crate::assets::CoverAssets;
use crate::font::UiFonts;
use crate::model::{TrackMeta, UiCommand, UiSnapshot, format_time};
use crate::theme::Palette;
use crate::views::{
    PillStyle, clickable_pill, container, container_auto, hdivider, spacer_grow, text_tracked,
    text_ui, vspacer_grow,
};

pub fn draw_sleeve_workspace(
    snap: &UiSnapshot,
    p: &Palette,
    fonts: &UiFonts,
    assets: &CoverAssets,
    commands: &mut Vec<UiCommand>,
    draw_scopes: impl FnOnce(),
) {
    let Some(track) = snap.active_track() else {
        return;
    };

    container_auto(
        LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: grow!(),
                height: grow!(),
            },
            padding: LayoutPadding::from(16),
            child_gap: 16,
            color: p.canvas,
            ..LayoutConfig::default()
        },
        || {
            draw_sleeve_card(snap, track, p, fonts, assets, commands);

            // Right column: Voice Scopes + Waveform Overview + Session Playlist
            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::TopToBottom,
                    sizing: LayoutSizing {
                        width: grow!(),
                        height: grow!(),
                    },
                    child_gap: 12,
                    ..LayoutConfig::default()
                },
                || {
                    draw_scopes();
                    draw_waveform_overview(snap, track, p, fonts, commands);
                    draw_session_playlist(snap, p, fonts, commands);
                },
            );
        },
    );
}

#[allow(clippy::too_many_lines)]
fn draw_sleeve_card(
    snap: &UiSnapshot,
    track: &TrackMeta,
    p: &Palette,
    fonts: &UiFonts,
    assets: &CoverAssets,
    commands: &mut Vec<UiCommand>,
) {
    container_auto(
        LayoutConfig {
            direction: LayoutDirection::TopToBottom,
            sizing: LayoutSizing {
                width: fixed!(340.0),
                height: grow!(),
            },
            padding: LayoutPadding::from(16),
            child_gap: 12,
            color: p.card,
            radius: CornerRadius::uniform(8.0),
            border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
            ..LayoutConfig::default()
        },
        || {
            // Large square cover artwork
            let cover = assets.get(track.cover);
            container(
                "sleeve_cover_art",
                LayoutConfig {
                    sizing: LayoutSizing {
                        width: fixed!(308.0),
                        height: fixed!(268.0),
                    },
                    color: p.card_elevated,
                    radius: CornerRadius::uniform(6.0),
                    border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
                    ..LayoutConfig::default()
                },
                || {
                    if Image::is_ready(cover) {
                        let _ = Painter::image(PainterImage {
                            x: 0.0,
                            y: 0.0,
                            w: 308.0,
                            h: 268.0,
                            image: cover,
                            ..PainterImage::default()
                        });
                    }
                },
            );

            // Eyebrow + Title + Artist
            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::TopToBottom,
                    sizing: LayoutSizing {
                        width: grow!(),
                        height: fit!(),
                    },
                    child_gap: 4,
                    ..LayoutConfig::default()
                },
                || {
                    let eyebrow = if track.year > 0 {
                        format!("{} · {}", track.collection, track.year)
                    } else {
                        track.collection.clone()
                    };
                    text_tracked(&eyebrow, fonts.mono, 10, p.accent, 1);
                    text_ui(&track.title, fonts.ui, 24, p.text_primary);
                    let artist_line = format!("{} · {}", track.artist, track.group);
                    text_ui(&artist_line, fonts.ui, 13, p.text_secondary);
                },
            );

            hdivider(p.border_subtle);

            // 2x2 Technical Metadata Grid
            let format_val = format!("{} · {}ch", track.format_ext, track.channels);
            let tempo_val = format!("{} BPM · Spd {:02}", track.bpm, track.speed);

            draw_meta_row(
                ("SOUND CHIP", &track.sound_chip, p.accent),
                ("FORMAT", &format_val, p.text_primary),
                p,
                fonts,
            );
            draw_meta_row(
                ("PLATFORM", &track.platform, p.text_primary),
                ("TEMPO", &tempo_val, p.text_primary),
                p,
                fonts,
            );

            vspacer_grow();

            // Footer: Subsong selector + LP Filter toggle
            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::LeftToRight,
                    sizing: LayoutSizing {
                        width: grow!(),
                        height: fit!(),
                    },
                    child_gap: 8,
                    child_alignment: LayoutChildAlignment {
                        x: LayoutAlignmentX::Left,
                        y: LayoutAlignmentY::Center,
                    },
                    ..LayoutConfig::default()
                },
                || {
                    let sub_btn = PillStyle {
                        font: fonts.mono,
                        font_size: 11,
                        bg: p.card_elevated,
                        border: p.border_subtle,
                        text_color: p.text_secondary,
                        pad_h: 8,
                        pad_v: 5,
                        radius: 5.0,
                    };
                    if clickable_pill("sleeve_sub_prev", "<", sub_btn) {
                        commands.push(UiCommand::StepSubsong(-1));
                    }

                    let sub_text =
                        format!("Subsong {} / {}", snap.subsong, track.subsong_count.max(1));
                    text_ui(&sub_text, fonts.mono, 11, p.text_secondary);

                    if clickable_pill("sleeve_sub_next", ">", sub_btn) {
                        commands.push(UiCommand::StepSubsong(1));
                    }

                    spacer_grow();

                    let (lp_label, lp_fill, lp_border, lp_fg) = if snap.lp_filter {
                        ("LP FILT ON", p.accent_soft, p.accent, p.accent)
                    } else {
                        (
                            "LP FILT OFF",
                            p.card_elevated,
                            p.border_subtle,
                            p.text_secondary,
                        )
                    };
                    if clickable_pill(
                        "sleeve_lp_filter",
                        lp_label,
                        PillStyle {
                            font: fonts.mono,
                            font_size: 10,
                            bg: lp_fill,
                            border: lp_border,
                            text_color: lp_fg,
                            pad_h: 10,
                            pad_v: 6,
                            radius: 5.0,
                        },
                    ) {
                        commands.push(UiCommand::ToggleLpFilter);
                    }
                },
            );
        },
    );
}

fn draw_meta_row(
    left: (&str, &str, Color),
    right: (&str, &str, Color),
    p: &Palette,
    fonts: &UiFonts,
) {
    container_auto(
        LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: grow!(),
                height: fit!(),
            },
            child_gap: 12,
            ..LayoutConfig::default()
        },
        || {
            draw_meta_cell(left.0, left.1, left.2, p, fonts);
            draw_meta_cell(right.0, right.1, right.2, p, fonts);
        },
    );
}

fn draw_meta_cell(label: &str, value: &str, value_color: Color, p: &Palette, fonts: &UiFonts) {
    container_auto(
        LayoutConfig {
            direction: LayoutDirection::TopToBottom,
            sizing: LayoutSizing {
                width: grow!(),
                height: fit!(),
            },
            child_gap: 3,
            ..LayoutConfig::default()
        },
        || {
            text_tracked(label, fonts.mono, 9, p.text_muted, 1);
            text_ui(value, fonts.mono, 12, value_color);
        },
    );
}

#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn draw_waveform_overview(
    snap: &UiSnapshot,
    track: &TrackMeta,
    p: &Palette,
    fonts: &UiFonts,
    commands: &mut Vec<UiCommand>,
) {
    let duration = track.duration_sec.max(1.0);
    let progress = (snap.elapsed_sec / duration).clamp(0.0, 1.0);
    let loop_ratio = track.loop_sec.map(|ls| (ls / duration).clamp(0.0, 1.0));

    container_auto(
        LayoutConfig {
            direction: LayoutDirection::TopToBottom,
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(76.0),
            },
            child_gap: 6,
            ..LayoutConfig::default()
        },
        || {
            container(
                "waveform_strip",
                LayoutConfig {
                    sizing: LayoutSizing {
                        width: grow!(),
                        height: fixed!(52.0),
                    },
                    color: p.card,
                    radius: CornerRadius::uniform(6.0),
                    border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
                    ..LayoutConfig::default()
                },
                || {
                    let sig = Item::behavior(
                        "waveform_strip",
                        ItemFlags::CLICKABLE | ItemFlags::DRAGGABLE,
                    );
                    let st = element_state("waveform_strip");
                    let w = if st.found && st.size.x > 1.0 {
                        st.size.x
                    } else {
                        840.0
                    };
                    let h = if st.found && st.size.y > 1.0 {
                        st.size.y
                    } else {
                        52.0
                    };

                    if (sig.clicked || st.active) && st.found && st.size.x > 1.0 {
                        let mouse = UiInput::mouse_position("waveform_strip");
                        let ratio = (mouse.x / st.size.x).clamp(0.0, 1.0);
                        commands.push(UiCommand::SeekRatio(ratio));
                    }

                    let count = snap.waveform_bars.len().max(1);
                    let step = w / count as f32;
                    let bar_w = (step * 0.45).clamp(1.5, 3.0);
                    let mid_y = h * 0.5;
                    let max_half = (h * 0.40).max(2.0);
                    let play_x = progress * w;

                    for (i, &amp) in snap.waveform_bars.iter().enumerate() {
                        let x = i as f32 * step + (step - bar_w) * 0.5;
                        let half = (amp * max_half).max(2.0);
                        let color = if x <= play_x {
                            p.waveform_lit
                        } else {
                            p.waveform_dim
                        };
                        Painter::rect(x, mid_y - half, bar_w, half * 2.0, color);
                    }

                    if let Some(lr) = loop_ratio {
                        let lx = lr * w;
                        Painter::vline(lx, 2.0, h - 4.0, p.loop_marker);
                    }

                    Painter::rect(
                        play_x.clamp(1.0, (w - 2.0).max(1.0)),
                        2.0,
                        2.0,
                        h - 4.0,
                        p.accent,
                    );
                },
            );

            // Timestamps row
            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::LeftToRight,
                    sizing: LayoutSizing {
                        width: grow!(),
                        height: fixed!(16.0),
                    },
                    child_alignment: LayoutChildAlignment {
                        x: LayoutAlignmentX::Left,
                        y: LayoutAlignmentY::Center,
                    },
                    ..LayoutConfig::default()
                },
                || {
                    text_ui(&format_time(snap.elapsed_sec), fonts.mono, 10, p.accent);
                    spacer_grow();
                    if let Some(ls) = track.loop_sec {
                        let loop_txt = format!("Loop @ {}", format_time(ls));
                        text_ui(&loop_txt, fonts.mono, 10, p.text_muted);
                    }
                    spacer_grow();
                    text_ui(
                        &format_time(track.duration_sec),
                        fonts.mono,
                        10,
                        p.text_muted,
                    );
                },
            );
        },
    );
}

fn draw_session_playlist(
    snap: &UiSnapshot,
    p: &Palette,
    fonts: &UiFonts,
    commands: &mut Vec<UiCommand>,
) {
    container_auto(
        LayoutConfig {
            direction: LayoutDirection::TopToBottom,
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
            // Header
            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::LeftToRight,
                    sizing: LayoutSizing {
                        width: grow!(),
                        height: fixed!(34.0),
                    },
                    padding: LayoutPadding {
                        left: 14,
                        right: 14,
                        top: 0,
                        bottom: 0,
                    },
                    child_alignment: LayoutChildAlignment {
                        x: LayoutAlignmentX::Left,
                        y: LayoutAlignmentY::Center,
                    },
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
                    text_tracked("SESSION PLAYLIST", fonts.mono, 10, p.text_muted, 1);
                    spacer_grow();
                    let count_txt = format!("{} playable modules", snap.tracks.len());
                    text_ui(&count_txt, fonts.mono, 10, p.text_muted);
                },
            );

            // Scrollable playlist rows
            Scroll::area_begin(
                "session_playlist_scroll",
                ScrollAreaConfig {
                    sizing: LayoutSizing {
                        width: grow!(),
                        height: grow!(),
                    },
                    direction: LayoutDirection::TopToBottom,
                    child_gap: 2,
                    padding: LayoutPadding::from(4),
                    background_color: Color::TRANSPARENT,
                    corner_radius: CornerRadius::uniform(0.0),
                    show_scrollbar: true,
                    ..ScrollAreaConfig::default()
                },
            );

            for (idx, track) in snap.tracks.iter().enumerate() {
                draw_playlist_row(idx, track, idx == snap.current_track, p, fonts, commands);
            }

            Scroll::area_end();
        },
    );
}

fn draw_playlist_row(
    idx: usize,
    track: &TrackMeta,
    is_current: bool,
    p: &Palette,
    fonts: &UiFonts,
    commands: &mut Vec<UiCommand>,
) {
    let row_id = format!("playlist_row_{idx}");
    let hovered = element_state(row_id.as_str()).hot;
    let bg = if is_current {
        p.row_active
    } else if hovered {
        p.row_hover
    } else {
        Color::TRANSPARENT
    };

    container(
        row_id.as_str(),
        LayoutConfig {
            direction: LayoutDirection::LeftToRight,
            sizing: LayoutSizing {
                width: grow!(),
                height: fixed!(44.0),
            },
            padding: LayoutPadding {
                left: 12,
                right: 12,
                top: 6,
                bottom: 6,
            },
            child_gap: 12,
            child_alignment: LayoutChildAlignment {
                x: LayoutAlignmentX::Left,
                y: LayoutAlignmentY::Center,
            },
            color: bg,
            radius: CornerRadius::uniform(5.0),
            ..LayoutConfig::default()
        },
        || {
            if Item::behavior(row_id.as_str(), ItemFlags::CLICKABLE).clicked {
                commands.push(UiCommand::SelectTrack(idx));
            }

            // Track index or active marker
            container_auto(
                LayoutConfig {
                    sizing: LayoutSizing {
                        width: fixed!(22.0),
                        height: fit!(),
                    },
                    child_alignment: LayoutChildAlignment::CENTER,
                    ..LayoutConfig::default()
                },
                || {
                    if is_current {
                        text_ui(">", fonts.mono, 12, p.accent);
                    } else {
                        let num = format!("{:02}", idx + 1);
                        text_ui(&num, fonts.mono, 11, p.text_muted);
                    }
                },
            );

            // Title + Artist · Platform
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
                    let title_color = if is_current { p.accent } else { p.text_primary };
                    text_ui(&track.title, fonts.ui, 13, title_color);
                    let sub = format!("{} · {}", track.artist, track.platform);
                    text_ui(&sub, fonts.ui, 11, p.text_muted);
                },
            );

            // Right specs: format, sound chip, duration
            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::LeftToRight,
                    sizing: LayoutSizing {
                        width: fit!(),
                        height: fit!(),
                    },
                    child_gap: 14,
                    child_alignment: LayoutChildAlignment::CENTER,
                    ..LayoutConfig::default()
                },
                || {
                    let fmt_color = if is_current {
                        p.accent
                    } else {
                        p.text_secondary
                    };
                    text_ui(&track.format_ext, fonts.mono, 11, fmt_color);
                    text_ui(&track.sound_chip, fonts.mono, 11, p.text_muted);
                    text_ui(
                        &format_time(track.duration_sec),
                        fonts.mono,
                        11,
                        p.text_secondary,
                    );
                },
            );
        },
    );
}
