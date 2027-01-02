//! Declarative global Settings screen rendering every module registered in
//! [`settings_store::SettingsStore`].
//!
//! All reads from [`SettingsStore`] are immutable during [`SettingsView::draw`];
//! edits accumulate in [`SettingsView`] and commit in [`SettingsView::apply_pending`].

use std::fmt::Write as _;

use flowi::{
    BorderWidthConfig, CornerRadius, LayoutAlignmentX, LayoutAlignmentY, LayoutBorder,
    LayoutChildAlignment, LayoutConfig, LayoutDirection, LayoutPadding, LayoutSizing, Scroll,
    ScrollAreaConfig, fit, fixed, grow,
};
use settings_store::{Layer, ModuleView, Setting, SettingKey, SettingValue, SettingsStore};

use crate::font::UiFonts;
use crate::theme::Palette;
use crate::views::{
    PillStyle, clickable_pill, container_auto, spacer_grow, text_tracked, text_ui,
    toggle_pill_colors,
};

enum PendingEdit {
    Set {
        module: String,
        id: String,
        value: SettingValue,
    },
    ResetModule {
        module: String,
    },
}

/// Pending native file-picker request emitted by a [`SettingValue::File`] row.
pub struct FilePickerRequest {
    pub module: String,
    pub id: String,
    pub title: String,
    pub extensions: String,
    pub current: String,
}

/// Stateful declarative settings panel for all host and plugin modules.
#[derive(Default)]
pub struct SettingsView {
    selected_module: Option<String>,
    pending: Vec<PendingEdit>,
    pending_picker: Option<FilePickerRequest>,
    scratch: String,
    value_buf: String,
}

impl SettingsView {
    /// Creates an empty settings view.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects the settings module to display by id.
    pub fn select_module(&mut self, module_id: &str) {
        self.selected_module = Some(module_id.to_owned());
    }

    /// Takes a pending file-picker request triggered by clicking `Browse`.
    pub fn take_file_picker_request(&mut self) -> Option<FilePickerRequest> {
        self.pending_picker.take()
    }

    /// Queues a picked file path for a [`SettingValue::File`] setting.
    pub fn set_file_value(&mut self, module: &str, id: &str, path: String) {
        self.push_set(module, id, SettingValue::Text(path));
    }

    /// Commits any pending UI edits to `store`.
    pub fn apply_pending(&mut self, store: &mut SettingsStore) {
        for edit in self.pending.drain(..) {
            match edit {
                PendingEdit::Set { module, id, value } => {
                    if let Err(err) =
                        store.set_at(SettingKey::new(&module, &id), Layer::Global, &value)
                    {
                        log::warn!("settings: failed to set {module}.{id}: {err:?}");
                    }
                }
                PendingEdit::ResetModule { module } => {
                    store.reset_all_at(&module, Layer::Global);
                }
            }
        }
    }

    /// Draws the global settings rail and the currently selected module's controls.
    pub fn draw(&mut self, store: &SettingsStore, p: &Palette, fonts: &UiFonts) {
        let modules = store.all_modules();
        let active_module = modules
            .iter()
            .find(|m| Some(m.id) == self.selected_module.as_deref())
            .or_else(|| modules.first());
        let active_id = active_module.map(|m| m.id);
        if self.selected_module.is_none() {
            self.selected_module = active_id.map(str::to_owned);
        }

        let mut next_selected: Option<String> = None;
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
                Self::draw_rail(&modules, active_id, &mut self.scratch, p, fonts, &mut next_selected);
                self.draw_panel(active_module, p, fonts);
            },
        );
        if let Some(id) = next_selected {
            self.selected_module = Some(id);
        }
    }

    fn draw_rail(
        all: &[ModuleView<'_>],
        active_id: Option<&str>,
        scratch: &mut String,
        p: &Palette,
        fonts: &UiFonts,
        next_selected: &mut Option<String>,
    ) {
        container_auto(
            LayoutConfig {
                direction: LayoutDirection::TopToBottom,
                sizing: LayoutSizing {
                    width: fixed!(220.0),
                    height: grow!(),
                },
                padding: LayoutPadding::from(12),
                child_gap: 6,
                color: p.card,
                radius: CornerRadius::uniform(8.0),
                border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
                ..LayoutConfig::default()
            },
            || {
                text_tracked("SETTINGS", fonts.mono, 11, p.accent, 1);
                if all.is_empty() {
                    text_ui("No settings registered", fonts.ui, 12, p.text_muted);
                    return;
                }
                let mut seen: Vec<&str> = Vec::new();
                for m in all {
                    let Some(cat) = m.category else { continue };
                    if seen.contains(&cat) {
                        continue;
                    }
                    seen.push(cat);
                    text_tracked(cat, fonts.mono, 10, p.text_muted, 1);
                    for item in all.iter().filter(|entry| entry.category == Some(cat)) {
                        Self::draw_rail_item(item, active_id, scratch, p, fonts, next_selected);
                    }
                }
                let mut drew_general = false;
                for item in all.iter().filter(|entry| entry.category.is_none()) {
                    if !drew_general {
                        text_tracked("General", fonts.mono, 10, p.text_muted, 1);
                        drew_general = true;
                    }
                    Self::draw_rail_item(item, active_id, scratch, p, fonts, next_selected);
                }
            },
        );
    }

    fn draw_rail_item(
        m: &ModuleView<'_>,
        active_id: Option<&str>,
        scratch: &mut String,
        p: &Palette,
        fonts: &UiFonts,
        next_selected: &mut Option<String>,
    ) {
        let selected = active_id == Some(m.id);
        scratch.clear();
        let _ = write!(scratch, "settings:mod:{}", m.id);
        let (bg, border, text_color) =
            toggle_pill_colors(selected, p, p.card_elevated, p.border_subtle, p.text_primary);
        if clickable_pill(
            scratch,
            m.display_name,
            PillStyle {
                font: fonts.ui,
                font_size: 12,
                bg,
                border,
                text_color,
                pad_h: 10,
                pad_v: 6,
                radius: 5.0,
            },
        ) {
            *next_selected = Some(m.id.to_owned());
        }
    }

    fn draw_panel(
        &mut self,
        active_module: Option<&ModuleView<'_>>,
        p: &Palette,
        fonts: &UiFonts,
    ) {
        Scroll::area_begin(
            "settings_panel_scroll",
            ScrollAreaConfig {
                sizing: LayoutSizing {
                    width: grow!(),
                    height: grow!(),
                },
                padding: LayoutPadding::from(16),
                child_gap: 12,
                background_color: p.card,
                show_scrollbar: true,
                ..ScrollAreaConfig::default()
            },
        );
        {
            let Some(module) = active_module else {
                text_ui("Select a settings module.", fonts.ui, 13, p.text_muted);
                Scroll::area_end();
                return;
            };

            container_auto(
                LayoutConfig {
                    direction: LayoutDirection::LeftToRight,
                    sizing: LayoutSizing {
                        width: grow!(),
                        height: fit!(),
                    },
                    child_alignment: LayoutChildAlignment {
                        x: LayoutAlignmentX::Left,
                        y: LayoutAlignmentY::Center,
                    },
                    ..LayoutConfig::default()
                },
                || {
                    text_ui(module.display_name, fonts.ui, 16, p.text_primary);
                    spacer_grow();
                    if clickable_pill(
                        "settings_reset_module",
                        "Reset to defaults",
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
                    ) {
                        self.pending.push(PendingEdit::ResetModule {
                            module: module.id.to_owned(),
                        });
                    }
                },
            );

            let mut last_group = "";
            for row in &module.rows {
                if !row.group.is_empty() && row.group != last_group {
                    last_group = &row.group;
                    text_tracked(last_group, fonts.mono, 11, p.accent, 1);
                }
                self.draw_row(module.id, row, p, fonts);
            }
        }
        Scroll::area_end();
    }

    fn draw_row(&mut self, module_id: &str, row: &Setting, p: &Palette, fonts: &UiFonts) {
        container_auto(
            LayoutConfig {
                direction: LayoutDirection::LeftToRight,
                sizing: LayoutSizing {
                    width: grow!(),
                    height: fit!(),
                },
                padding: LayoutPadding {
                    left: 12,
                    right: 12,
                    top: 10,
                    bottom: 10,
                },
                child_gap: 12,
                child_alignment: LayoutChildAlignment {
                    x: LayoutAlignmentX::Left,
                    y: LayoutAlignmentY::Center,
                },
                color: p.card_elevated,
                radius: CornerRadius::uniform(6.0),
                border: LayoutBorder::solid(p.border_subtle, BorderWidthConfig::all(1)),
                ..LayoutConfig::default()
            },
            || {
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
                        text_ui(&row.name, fonts.ui, 13, p.text_primary);
                        if !row.desc.is_empty() {
                            text_ui(&row.desc, fonts.ui, 11, p.text_muted);
                        }
                    },
                );

                self.draw_control(module_id, row, p, fonts);
            },
        );
    }

    fn draw_control(&mut self, module_id: &str, row: &Setting, p: &Palette, fonts: &UiFonts) {
        match &row.value {
            SettingValue::Bool(val) => {
                self.scratch.clear();
                let _ = write!(self.scratch, "set:bool:{module_id}:{}", row.id);
                if clickable_pill(
                    &self.scratch,
                    if *val { "On" } else { "Off" },
                    control_pill_style(*val, p, fonts),
                ) {
                    self.push_set(module_id, &row.id, SettingValue::Bool(!*val));
                }
            }
            SettingValue::Int { value, range } => {
                self.draw_int_stepper(module_id, &row.id, *value, *range, p, fonts);
            }
            SettingValue::Float { value, range } => {
                self.draw_float_stepper(module_id, &row.id, *value, *range, p, fonts);
            }
            SettingValue::Vec2 { value, range } => {
                self.draw_vec_steppers(
                    module_id,
                    &row.id,
                    &value[..],
                    range.as_ref().map(|(lo, hi)| (&lo[..], &hi[..])),
                    p,
                    fonts,
                );
            }
            SettingValue::Vec3 { value, range } => {
                self.draw_vec_steppers(
                    module_id,
                    &row.id,
                    &value[..],
                    range.as_ref().map(|(lo, hi)| (&lo[..], &hi[..])),
                    p,
                    fonts,
                );
            }
            SettingValue::IntChoice { value, choices } => {
                let mut picked = None;
                let scratch = &mut self.scratch;
                container_auto(row_controls_layout(), || {
                    for (label, candidate) in choices {
                        scratch.clear();
                        let _ = write!(scratch, "set:ichoice:{module_id}:{}:{candidate}", row.id);
                        if clickable_pill(
                            scratch,
                            label,
                            control_pill_style(*candidate == *value, p, fonts),
                        ) {
                            picked = Some(*candidate);
                        }
                    }
                });
                if let Some(candidate) = picked {
                    self.push_set(
                        module_id,
                        &row.id,
                        SettingValue::Int {
                            value: candidate,
                            range: None,
                        },
                    );
                }
            }
            SettingValue::StringChoice { value, choices } => {
                let mut picked = None;
                let scratch = &mut self.scratch;
                container_auto(row_controls_layout(), || {
                    for (idx, (label, candidate)) in choices.iter().enumerate() {
                        scratch.clear();
                        let _ = write!(scratch, "set:schoice:{module_id}:{}:{idx}", row.id);
                        if clickable_pill(
                            scratch,
                            label,
                            control_pill_style(candidate == value, p, fonts),
                        ) {
                            picked = Some(candidate.clone());
                        }
                    }
                });
                if let Some(candidate) = picked {
                    self.push_set(module_id, &row.id, SettingValue::Text(candidate));
                }
            }
            SettingValue::File { value, extensions } => {
                self.draw_file_picker(module_id, row, value, extensions, p, fonts);
            }
            SettingValue::Text(_) | SettingValue::Action { .. } | SettingValue::Display(_) => {
                let label = row.value.display_text();
                text_ui(&label, fonts.mono, 12, p.text_secondary);
            }
        }
    }

    fn draw_file_picker(
        &mut self,
        module_id: &str,
        row: &Setting,
        value: &str,
        extensions: &str,
        p: &Palette,
        fonts: &UiFonts,
    ) {
        let mut browse = false;
        let mut clear = false;
        let display = if value.is_empty() { "(default)" } else { value };
        let scratch = &mut self.scratch;
        container_auto(row_controls_layout(), || {
            text_ui(display, fonts.mono, 11, p.text_secondary);
            scratch.clear();
            let _ = write!(scratch, "set:file:{module_id}:{}:browse", row.id);
            if clickable_pill(scratch, "Browse", control_pill_style(false, p, fonts)) {
                browse = true;
            }
            if !value.is_empty() {
                scratch.truncate(scratch.len().saturating_sub(6));
                scratch.push_str("clear");
                if clickable_pill(scratch, "Clear", control_pill_style(false, p, fonts)) {
                    clear = true;
                }
            }
        });
        if browse {
            self.pending_picker = Some(FilePickerRequest {
                module: module_id.to_owned(),
                id: row.id.clone(),
                title: row.name.clone(),
                extensions: extensions.to_owned(),
                current: value.to_owned(),
            });
        } else if clear {
            self.push_set(module_id, &row.id, SettingValue::Text(String::new()));
        }
    }

    fn push_set(&mut self, module: &str, id: &str, value: SettingValue) {
        self.pending.push(PendingEdit::Set {
            module: module.to_owned(),
            id: id.to_owned(),
            value,
        });
    }

    fn draw_int_stepper(
        &mut self,
        module_id: &str,
        id: &str,
        value: i32,
        range: Option<(i32, i32)>,
        p: &Palette,
        fonts: &UiFonts,
    ) {
        self.value_buf.clear();
        let _ = write!(self.value_buf, "{value}");
        let mut delta = 0i8;
        let scratch = &mut self.scratch;
        let txt = &self.value_buf;
        container_auto(row_controls_layout(), || {
            delta = stepper_delta(scratch, "int", module_id, id, None, txt, p, fonts);
        });
        if delta != 0 {
            let next = clamp_i32(value.saturating_add(i32::from(delta)), range);
            self.push_set(module_id, id, SettingValue::Int { value: next, range: None });
        }
    }

    fn draw_float_stepper(
        &mut self,
        module_id: &str,
        id: &str,
        value: f32,
        range: Option<(f32, f32)>,
        p: &Palette,
        fonts: &UiFonts,
    ) {
        let mut next = None;
        let scratch = &mut self.scratch;
        let value_buf = &mut self.value_buf;
        container_auto(row_controls_layout(), || {
            next = step_float(scratch, value_buf, "flt", module_id, id, None, value, range, p, fonts);
        });
        if let Some(next) = next {
            self.push_set(
                module_id,
                id,
                SettingValue::Float {
                    value: next,
                    range: None,
                },
            );
        }
    }

    fn draw_vec_steppers(
        &mut self,
        module_id: &str,
        id: &str,
        values: &[f32],
        range: Option<(&[f32], &[f32])>,
        p: &Palette,
        fonts: &UiFonts,
    ) {
        const AXES: [&str; 3] = ["X", "Y", "Z"];
        let mut updated: Option<SettingValue> = None;
        let scratch = &mut self.scratch;
        let value_buf = &mut self.value_buf;
        container_auto(row_controls_layout(), || {
            for (axis, &val) in values.iter().enumerate() {
                let axis_range = range.map(|(lo, hi)| (lo[axis], hi[axis]));
                text_ui(
                    AXES.get(axis).copied().unwrap_or("?"),
                    fonts.mono,
                    11,
                    p.text_muted,
                );
                if let Some(next_val) = step_float(
                    scratch,
                    value_buf,
                    "vec",
                    module_id,
                    id,
                    Some(axis),
                    val,
                    axis_range,
                    p,
                    fonts,
                ) {
                    let mut buf = [0.0f32; 3];
                    let n = values.len().min(3);
                    buf[..n].copy_from_slice(&values[..n]);
                    buf[axis] = next_val;
                    updated = vec_setting_value(&buf[..n]);
                }
            }
        });
        if let Some(sv) = updated {
            self.push_set(module_id, id, sv);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn step_float(
    scratch: &mut String,
    value_buf: &mut String,
    kind: &str,
    module_id: &str,
    id: &str,
    axis: Option<usize>,
    value: f32,
    range: Option<(f32, f32)>,
    p: &Palette,
    fonts: &UiFonts,
) -> Option<f32> {
    let (step, decimals) = float_step_and_precision(range);
    value_buf.clear();
    let _ = write!(value_buf, "{value:.decimals$}");
    let delta = stepper_delta(scratch, kind, module_id, id, axis, value_buf, p, fonts);
    (delta != 0).then(|| clamp_f32(value + f32::from(delta) * step, range))
}

#[allow(clippy::too_many_arguments)]
fn stepper_delta(
    scratch: &mut String,
    kind: &str,
    module_id: &str,
    id: &str,
    axis: Option<usize>,
    display: &str,
    p: &Palette,
    fonts: &UiFonts,
) -> i8 {
    let mut delta = 0i8;
    scratch.clear();
    match axis {
        Some(ax) => {
            let _ = write!(scratch, "set:{kind}:{module_id}:{id}:{ax}:dec");
        }
        None => {
            let _ = write!(scratch, "set:{kind}:{module_id}:{id}:dec");
        }
    }
    if clickable_pill(scratch, "-", control_pill_style(false, p, fonts)) {
        delta = -1;
    }
    text_ui(display, fonts.mono, 12, p.text_primary);
    scratch.truncate(scratch.len().saturating_sub(3));
    scratch.push_str("inc");
    if clickable_pill(scratch, "+", control_pill_style(false, p, fonts)) {
        delta = 1;
    }
    delta
}

fn vec_setting_value(values: &[f32]) -> Option<SettingValue> {
    match values {
        [x, y] => Some(SettingValue::Vec2 {
            value: [*x, *y],
            range: None,
        }),
        [x, y, z] => Some(SettingValue::Vec3 {
            value: [*x, *y, *z],
            range: None,
        }),
        _ => None,
    }
}

fn row_controls_layout() -> LayoutConfig {
    LayoutConfig {
        direction: LayoutDirection::LeftToRight,
        sizing: LayoutSizing {
            width: fit!(),
            height: fit!(),
        },
        child_gap: 6,
        child_alignment: LayoutChildAlignment::CENTER,
        ..LayoutConfig::default()
    }
}

fn control_pill_style(active: bool, p: &Palette, fonts: &UiFonts) -> PillStyle {
    let (bg, border, text_color) =
        toggle_pill_colors(active, p, p.card, p.border_strong, p.text_primary);
    PillStyle {
        font: fonts.mono,
        font_size: 11,
        bg,
        border,
        text_color,
        pad_h: 8,
        pad_v: 4,
        radius: 4.0,
    }
}

fn clamp_i32(value: i32, range: Option<(i32, i32)>) -> i32 {
    match range {
        Some((lo, hi)) if lo <= hi => value.clamp(lo, hi),
        _ => value,
    }
}

fn clamp_f32(value: f32, range: Option<(f32, f32)>) -> f32 {
    match range {
        Some((lo, hi)) if lo.is_finite() && hi.is_finite() && lo <= hi => value.clamp(lo, hi),
        _ => value,
    }
}

fn float_step_and_precision(range: Option<(f32, f32)>) -> (f32, usize) {
    let Some((lo, hi)) = range else {
        return (0.2, 2);
    };
    let span = (hi - lo).abs();
    if !span.is_finite() || span == 0.0 {
        (0.1, 2)
    } else if span >= 50.0 {
        (10.0, 1)
    } else if span >= 10.0 {
        (1.0, 1)
    } else if span >= 1.0 {
        (0.2, 2)
    } else {
        ((span / 10.0).max(0.001), 3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use settings_store::ModuleSpec;

    #[test]
    fn apply_pending_commits_edits_and_resets_module() {
        let rows = [
            Setting::new("flag", "Flag", SettingValue::Bool(false)),
            Setting::new(
                "gain",
                "Gain",
                SettingValue::Float {
                    value: 100.0,
                    range: Some((0.0, 400.0)),
                },
            ),
        ];
        let mut store = SettingsStore::new();
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "libopenmpt",
                category: Some("Playback Plugins"),
                display_name: "libopenmpt",
                rows: &rows,
            }),
            Ok(())
        );

        let mut view = SettingsView::new();
        view.push_set("libopenmpt", "flag", SettingValue::Bool(true));
        view.push_set(
            "libopenmpt",
            "gain",
            SettingValue::Float {
                value: 120.0,
                range: None,
            },
        );
        view.apply_pending(&mut store);
        assert_eq!(
            store.get_bool(
                SettingKey::new("libopenmpt", "flag"),
                settings_store::Lookup::GLOBAL,
            ),
            Some(true)
        );
        assert_eq!(
            store.get_f32(
                SettingKey::new("libopenmpt", "gain"),
                settings_store::Lookup::GLOBAL,
            ),
            Some(120.0)
        );

        view.pending.push(PendingEdit::ResetModule {
            module: "libopenmpt".to_owned(),
        });
        view.apply_pending(&mut store);
        assert_eq!(
            store.get_bool(
                SettingKey::new("libopenmpt", "flag"),
                settings_store::Lookup::GLOBAL,
            ),
            Some(false)
        );
        assert_eq!(
            store.get_f32(
                SettingKey::new("libopenmpt", "gain"),
                settings_store::Lookup::GLOBAL,
            ),
            Some(100.0)
        );
    }

    #[test]
    fn set_file_value_sets_and_clears_file_setting() {
        let rows = [Setting::new("bank", "Bank", SettingValue::file("", "dls"))];
        let mut store = SettingsStore::new();
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "ember",
                category: Some("Playback Plugins"),
                display_name: "ember",
                rows: &rows,
            }),
            Ok(())
        );
        let mut view = SettingsView::new();
        view.set_file_value("ember", "bank", "/tmp/gm.dls".to_owned());
        view.apply_pending(&mut store);
        assert_eq!(
            store.get_str(
                SettingKey::new("ember", "bank"),
                settings_store::Lookup::GLOBAL,
            ),
            Some("/tmp/gm.dls")
        );
        view.set_file_value("ember", "bank", String::new());
        view.apply_pending(&mut store);
        assert_eq!(
            store.get_str(
                SettingKey::new("ember", "bank"),
                settings_store::Lookup::GLOBAL,
            ),
            Some("")
        );
    }

    #[test]
    fn clamp_and_float_step_helpers_handle_bounds() {
        assert_eq!(clamp_i32(500, Some((0, 200))), 200);
        assert_eq!(clamp_i32(-5, Some((0, 200))), 0);
        assert_eq!(clamp_i32(10, Some((50, 0))), 10);
        assert!((clamp_f32(5.0, Some((0.0, 4.0))) - 4.0).abs() < f32::EPSILON);
        assert!((clamp_f32(-1.0, Some((0.0, 4.0))) - 0.0).abs() < f32::EPSILON);
        assert_eq!(float_step_and_precision(Some((0.0, 400.0))), (10.0, 1));
        assert_eq!(float_step_and_precision(Some((0.01, 4.0))), (0.2, 2));
        assert_eq!(float_step_and_precision(Some((0.0, 0.5))), (0.05, 3));
        assert_eq!(float_step_and_precision(None), (0.2, 2));
    }
}
