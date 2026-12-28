use flowi::{
    Color, Theme, ThemeBorder, ThemeColors, ThemeFeedback, ThemeInteractive, ThemeSurface,
    ThemeText,
};

use crate::model::ThemeKind;

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub canvas: Color,
    pub topbar: Color,
    pub subbar: Color,
    pub card: Color,
    pub card_elevated: Color,
    pub row_hover: Color,
    pub row_active: Color,
    pub border_subtle: Color,
    pub border_strong: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub accent_fg: Color,
    pub loop_marker: Color,
    pub waveform_dim: Color,
    pub waveform_lit: Color,
    pub scope_grid: Color,
    pub voice_colors: [Color; 4],
}

impl Palette {
    #[must_use]
    pub const fn for_theme(kind: ThemeKind) -> Self {
        match kind {
            ThemeKind::Modern => Self::modern(),
            ThemeKind::RetroAmber => Self::retro_amber(),
            ThemeKind::RetroFt2 => Self::retro_ft2(),
        }
    }

    #[must_use]
    pub const fn modern() -> Self {
        Self {
            canvas: Color::rgb(6, 9, 15),
            topbar: Color::rgb(8, 12, 19),
            subbar: Color::rgb(7, 10, 16),
            card: Color::rgb(10, 14, 22),
            card_elevated: Color::rgb(14, 20, 31),
            row_hover: Color::rgb(17, 24, 38),
            row_active: Color::rgba(34, 211, 238, 28),
            border_subtle: Color::rgb(22, 31, 46),
            border_strong: Color::rgb(35, 49, 72),
            text_primary: Color::rgb(235, 241, 249),
            text_secondary: Color::rgb(138, 154, 178),
            text_muted: Color::rgb(86, 101, 126),
            accent: Color::rgb(34, 211, 238),
            accent_soft: Color::rgba(34, 211, 238, 36),
            accent_fg: Color::rgb(6, 10, 16),
            loop_marker: Color::rgb(245, 158, 11),
            waveform_dim: Color::rgb(44, 56, 76),
            waveform_lit: Color::rgb(34, 211, 238),
            scope_grid: Color::rgba(148, 175, 214, 18),
            voice_colors: [
                Color::rgb(34, 211, 238),
                Color::rgb(34, 197, 94),
                Color::rgb(245, 158, 11),
                Color::rgb(168, 85, 247),
            ],
        }
    }

    #[must_use]
    pub const fn retro_amber() -> Self {
        Self {
            canvas: Color::rgb(12, 10, 7),
            topbar: Color::rgb(18, 14, 9),
            subbar: Color::rgb(15, 12, 8),
            card: Color::rgb(20, 16, 11),
            card_elevated: Color::rgb(28, 22, 15),
            row_hover: Color::rgb(38, 30, 20),
            row_active: Color::rgba(255, 176, 0, 36),
            border_subtle: Color::rgb(51, 39, 24),
            border_strong: Color::rgb(82, 62, 36),
            text_primary: Color::rgb(255, 223, 158),
            text_secondary: Color::rgb(194, 155, 89),
            text_muted: Color::rgb(125, 98, 56),
            accent: Color::rgb(255, 176, 0),
            accent_soft: Color::rgba(255, 176, 0, 38),
            accent_fg: Color::rgb(12, 10, 7),
            loop_marker: Color::rgb(255, 123, 41),
            waveform_dim: Color::rgb(88, 66, 36),
            waveform_lit: Color::rgb(255, 176, 0),
            scope_grid: Color::rgba(255, 176, 0, 22),
            voice_colors: [
                Color::rgb(255, 176, 0),
                Color::rgb(255, 140, 26),
                Color::rgb(230, 194, 60),
                Color::rgb(255, 94, 58),
            ],
        }
    }

    #[must_use]
    pub const fn retro_ft2() -> Self {
        Self {
            canvas: Color::rgb(14, 19, 27),
            topbar: Color::rgb(22, 30, 43),
            subbar: Color::rgb(18, 25, 36),
            card: Color::rgb(22, 30, 43),
            card_elevated: Color::rgb(30, 41, 59),
            row_hover: Color::rgb(37, 51, 72),
            row_active: Color::rgba(56, 189, 248, 38),
            border_subtle: Color::rgb(42, 58, 82),
            border_strong: Color::rgb(65, 89, 122),
            text_primary: Color::rgb(226, 236, 248),
            text_secondary: Color::rgb(142, 165, 196),
            text_muted: Color::rgb(93, 116, 148),
            accent: Color::rgb(56, 189, 248),
            accent_soft: Color::rgba(56, 189, 248, 38),
            accent_fg: Color::rgb(10, 15, 22),
            loop_marker: Color::rgb(251, 191, 36),
            waveform_dim: Color::rgb(58, 78, 108),
            waveform_lit: Color::rgb(56, 189, 248),
            scope_grid: Color::rgba(125, 211, 252, 20),
            voice_colors: [
                Color::rgb(56, 189, 248),
                Color::rgb(74, 222, 128),
                Color::rgb(251, 191, 36),
                Color::rgb(251, 113, 133),
            ],
        }
    }

    #[must_use]
    pub const fn voice_color(&self, index: usize) -> Color {
        self.voice_colors[index % self.voice_colors.len()]
    }
}

pub fn apply_flowi_theme(p: &Palette) {
    let colors = ThemeColors {
        surface: ThemeSurface {
            base: p.canvas,
            elevated: p.card,
            overlay: p.card_elevated,
            selected: p.row_active,
        },
        text: ThemeText {
            primary: p.text_primary,
            secondary: p.text_secondary,
            accent: p.accent,
        },
        interactive: ThemeInteractive {
            base: p.card_elevated,
            hover: p.row_hover,
            press: p.border_strong,
            focus: p.accent,
            disabled: p.text_muted,
        },
        border: ThemeBorder {
            default_color: p.border_strong,
            focus: p.accent,
            separator: p.border_subtle,
        },
        feedback: ThemeFeedback {
            success: Color::rgb(34, 197, 94),
            warning: p.loop_marker,
            error: Color::rgb(239, 68, 68),
            info: p.accent,
        },
    };
    Theme::update(&colors);
}
