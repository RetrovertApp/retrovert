//! Domain types for [`crate::SettingsStore`]: scope levels, keys, typed values,
//! and module descriptors.

use serde_json::{Value, json};

/// Ordered override scope index, widest first (`0` is always global).
///
/// Hosts configure named override scopes above global via
/// [`crate::SettingsStore::with_scopes`], for example `["system", "game"]`
/// (giving `ScopeLevel(1)` for `"system"` and `ScopeLevel(2)` for `"game"`) or
/// `["ext"]` for per-file-extension overrides (`ScopeLevel(1)`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScopeLevel(pub u8);

impl ScopeLevel {
    /// Global scope (`0`), always valid for every registered setting.
    pub const GLOBAL: Self = Self(0);

    /// Returns `true` when this level is [`Self::GLOBAL`].
    #[must_use]
    pub const fn is_global(self) -> bool {
        self.0 == 0
    }
}

/// Target layer for a write or reset operation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Layer<'a> {
    /// Base global value.
    Global,
    /// Named override scope (e.g. `"ext"`, `"system"`, `"game"`) and its key
    /// (e.g. `"mod"`, `"amiga"`, `"turrican2"`).
    Override {
        /// Scope name as registered with the store.
        scope: &'a str,
        /// Key within that scope.
        key: &'a str,
    },
}

impl<'a> Layer<'a> {
    /// Constructs a named override layer.
    #[must_use]
    pub const fn override_at(scope: &'a str, key: &'a str) -> Self {
        Self::Override { scope, key }
    }
}

/// Identifies one setting row within one module.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SettingKey<'a> {
    /// Module namespace (for example `"retrovert.scopes"` or `"libopenmpt"`).
    pub module: &'a str,
    /// Setting identifier unique within `module`.
    pub id: &'a str,
}

impl<'a> SettingKey<'a> {
    /// Constructs a setting key from `module` and `id`.
    #[must_use]
    pub const fn new(module: &'a str, id: &'a str) -> Self {
        Self { module, id }
    }
}

/// Resolution query for reading an effective value across override scopes.
///
/// Pairs are `(scope_name, scope_key)` (for example `&[("ext", "mod")]` or
/// `&[("system", "amiga"), ("game", "turrican2")]`). The store checks scopes
/// from narrowest (highest [`ScopeLevel`]) down to [`ScopeLevel::GLOBAL`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Lookup<'a> {
    /// Scope/key pairs to consult before falling back to global.
    pub overrides: &'a [(&'a str, &'a str)],
}

impl<'a> Lookup<'a> {
    /// Lookup that resolves directly at global scope.
    pub const GLOBAL: Self = Self { overrides: &[] };

    /// Constructs a lookup from `(scope_name, scope_key)` pairs.
    #[must_use]
    pub const fn new(overrides: &'a [(&'a str, &'a str)]) -> Self {
        Self { overrides }
    }

    /// Finds the key for a given `scope_name` in this lookup.
    #[must_use]
    pub fn key_for(&self, scope_name: &str) -> Option<&'a str> {
        self.overrides
            .iter()
            .rev()
            .find(|(scope, _)| *scope == scope_name)
            .map(|(_, key)| *key)
    }
}

/// Descriptor used to register one settings module in [`crate::SettingsStore`].
#[derive(Copy, Clone, Debug)]
pub struct ModuleSpec<'a> {
    /// Unique module identifier (e.g. `"retrovert.scopes"`).
    pub id: &'a str,
    /// Optional top-level category shown in a global settings UI, or `None` for
    /// standalone modules.
    pub category: Option<&'a str>,
    /// Human-readable display name shown in the settings UI.
    pub display_name: &'a str,
    /// Ordered declarative setting rows and their defaults.
    pub rows: &'a [Setting],
}

/// Validation or lookup failure returned by settings store mutations.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SettingsError {
    /// No setting with the requested id exists in the module.
    NotFound,
    /// A setting id appeared more than once in a module registration.
    DuplicatedId,
    /// The incoming value does not match the registered setting type.
    WrongType,
    /// No module with the requested name is registered.
    ModuleNotFound,
    /// The value lies outside the setting's declared bounds or choice list, or is non-finite.
    OutOfRange,
    /// The target override scope is narrower than the setting's ceiling.
    ScopeAboveCeiling,
    /// The target override scope name is not configured on this store.
    UnknownScope,
    /// Module or setting identifier is empty or contains invalid path characters.
    InvalidId,
}

/// Typed value carried by one setting row.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingValue {
    /// Boolean toggle.
    Bool(bool),
    /// Signed 32-bit integer with optional inclusive `[min, max]` range.
    Int {
        /// Current value.
        value: i32,
        /// Optional inclusive `(min, max)` bounds.
        range: Option<(i32, i32)>,
    },
    /// 32-bit floating-point value with optional inclusive `[min, max]` range.
    Float {
        /// Current value.
        value: f32,
        /// Optional inclusive `(min, max)` bounds.
        range: Option<(f32, f32)>,
    },
    /// 2D float vector with optional per-axis inclusive `[min, max]` bounds.
    Vec2 {
        /// Current `[x, y]` value.
        value: [f32; 2],
        /// Optional per-axis inclusive `(min, max)` bounds.
        range: Option<([f32; 2], [f32; 2])>,
    },
    /// 3D float vector with optional per-axis inclusive `[min, max]` bounds.
    Vec3 {
        /// Current `[x, y, z]` value.
        value: [f32; 3],
        /// Optional per-axis inclusive `(min, max)` bounds.
        range: Option<([f32; 3], [f32; 3])>,
    },
    /// Integer restricted to a labeled set of choices.
    IntChoice {
        /// Currently selected integer value.
        value: i32,
        /// `(label, value)` choices.
        choices: Vec<(String, i32)>,
    },
    /// String restricted to a labeled set of choices.
    StringChoice {
        /// Currently selected string value.
        value: String,
        /// `(label, value)` choices.
        choices: Vec<(String, String)>,
    },
    /// File-path setting with an optional extension filter (e.g. `"dls,sf2"`).
    File {
        /// Current path string (empty when unset).
        value: String,
        /// Optional comma-separated extension filter.
        extensions: String,
    },
    /// Free-form text string.
    Text(String),
    /// Non-persisted button row that triggers a host action.
    Action {
        /// Stable action identifier.
        action: String,
        /// Button label.
        label: String,
    },
    /// Non-persisted read-only status/info row.
    Display(String),
}

impl SettingValue {
    /// Constructs a [`Self::File`] setting value.
    #[must_use]
    pub fn file(value: impl Into<String>, extensions: impl Into<String>) -> Self {
        Self::File {
            value: value.into(),
            extensions: extensions.into(),
        }
    }

    /// Formats a concise human-readable representation of the current value.
    #[must_use]
    pub fn display_text(&self) -> String {
        match self {
            Self::Bool(v) => if *v { "On" } else { "Off" }.to_owned(),
            Self::Int { value, .. } => value.to_string(),
            Self::Float { value, .. } => format!("{value:.2}"),
            Self::Vec2 { value, .. } => format!("{:.2}, {:.2}", value[0], value[1]),
            Self::Vec3 { value, .. } => {
                format!("{:.2}, {:.2}, {:.2}", value[0], value[1], value[2])
            }
            Self::IntChoice { value, choices } => choices
                .iter()
                .find(|(_, candidate)| candidate == value)
                .map_or_else(|| value.to_string(), |(label, _)| label.clone()),
            Self::StringChoice { value, choices } => choices
                .iter()
                .find(|(_, candidate)| candidate == value)
                .map_or_else(|| value.clone(), |(label, _)| label.clone()),
            Self::File { value, .. } => {
                if value.is_empty() {
                    "<unset>".to_owned()
                } else {
                    value.clone()
                }
            }
            Self::Action { label, .. } => label.clone(),
            Self::Text(text) | Self::Display(text) => text.clone(),
        }
    }

    /// Extracts a `bool` value if this variant is [`Self::Bool`].
    #[must_use]
    pub const fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// Extracts an `i32` value if this variant is [`Self::Int`] or [`Self::IntChoice`].
    #[must_use]
    pub const fn as_i32(&self) -> Option<i32> {
        match self {
            Self::Int { value, .. } | Self::IntChoice { value, .. } => Some(*value),
            _ => None,
        }
    }

    /// Extracts an `f32` value if this variant is [`Self::Float`].
    #[must_use]
    pub const fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Float { value, .. } => Some(*value),
            _ => None,
        }
    }

    /// Extracts a `[f32; 2]` value if this variant is [`Self::Vec2`].
    #[must_use]
    pub const fn as_vec2(&self) -> Option<[f32; 2]> {
        match self {
            Self::Vec2 { value, .. } => Some(*value),
            _ => None,
        }
    }

    /// Extracts a `[f32; 3]` value if this variant is [`Self::Vec3`].
    #[must_use]
    pub const fn as_vec3(&self) -> Option<[f32; 3]> {
        match self {
            Self::Vec3 { value, .. } => Some(*value),
            _ => None,
        }
    }

    /// Extracts a `&str` value if this variant holds string data.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::StringChoice { value, .. }
            | Self::File { value, .. }
            | Self::Text(value)
            | Self::Display(value) => Some(value),
            _ => None,
        }
    }

    /// Validates that this setting's declared bounds and default value are well-formed.
    pub(crate) fn validate_schema(&self) -> Result<(), SettingsError> {
        match self {
            Self::Int { value, range } => validate_int_range(*value, *range)?,
            Self::Float { value, range } => {
                validate_float(*value, *range)?;
            }
            Self::Vec2 { value, range } => validate_floats(value, range.as_ref())?,
            Self::Vec3 { value, range } => validate_floats(value, range.as_ref())?,
            Self::IntChoice { value, choices } => {
                if !choices.iter().any(|(_, c)| c == value) {
                    return Err(SettingsError::OutOfRange);
                }
            }
            Self::StringChoice { value, choices } => {
                if !choices.iter().any(|(_, c)| c == value) {
                    return Err(SettingsError::OutOfRange);
                }
            }
            Self::Bool(_)
            | Self::File { .. }
            | Self::Text(_)
            | Self::Action { .. }
            | Self::Display(_) => {}
        }
        Ok(())
    }

    pub(crate) fn validated(&self, incoming: &Self) -> Result<Self, SettingsError> {
        let mut next = self.clone();
        next.apply(incoming)?;
        Ok(next)
    }

    #[allow(clippy::float_cmp)]
    pub(crate) fn same_value(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (
                Self::Int { value: a, .. } | Self::IntChoice { value: a, .. },
                Self::Int { value: b, .. } | Self::IntChoice { value: b, .. },
            ) => a == b,
            (Self::Float { value: a, .. }, Self::Float { value: b, .. }) => a == b,
            (Self::Vec2 { value: a, .. }, Self::Vec2 { value: b, .. }) => a == b,
            (Self::Vec3 { value: a, .. }, Self::Vec3 { value: b, .. }) => a == b,
            (
                Self::StringChoice { value: a, .. } | Self::File { value: a, .. } | Self::Text(a),
                Self::StringChoice { value: b, .. } | Self::File { value: b, .. } | Self::Text(b),
            ) => a == b,
            _ => false,
        }
    }

    pub(crate) fn apply(&mut self, incoming: &Self) -> Result<(), SettingsError> {
        match self {
            Self::Bool(target) => {
                *target = incoming.as_bool().ok_or(SettingsError::WrongType)?;
            }
            Self::Int { value, range } => {
                let v = incoming.as_i32().ok_or(SettingsError::WrongType)?;
                validate_int_range(v, *range)?;
                *value = v;
            }
            Self::Float { value, range } => {
                let v = incoming.as_f32().ok_or(SettingsError::WrongType)?;
                validate_float(v, *range)?;
                *value = v;
            }
            Self::Vec2 { value, range } => {
                let v = incoming.as_vec2().ok_or(SettingsError::WrongType)?;
                validate_floats(&v, range.as_ref())?;
                *value = v;
            }
            Self::Vec3 { value, range } => {
                let v = incoming.as_vec3().ok_or(SettingsError::WrongType)?;
                validate_floats(&v, range.as_ref())?;
                *value = v;
            }
            Self::IntChoice { value, choices } => {
                let v = incoming.as_i32().ok_or(SettingsError::WrongType)?;
                if !choices.iter().any(|(_, candidate)| *candidate == v) {
                    return Err(SettingsError::OutOfRange);
                }
                *value = v;
            }
            Self::StringChoice { value, choices } => {
                let s = incoming.as_str().ok_or(SettingsError::WrongType)?;
                let matched = choices
                    .iter()
                    .find(|(_, candidate)| candidate == s)
                    .ok_or(SettingsError::OutOfRange)?;
                value.clone_from(&matched.1);
            }
            Self::File { value, .. } | Self::Text(value) => {
                let s = incoming.as_str().ok_or(SettingsError::WrongType)?;
                s.clone_into(value);
            }
            Self::Action { .. } | Self::Display(_) => {
                return Err(SettingsError::WrongType);
            }
        }
        Ok(())
    }

    pub(crate) fn to_json(&self) -> Option<Value> {
        match self {
            Self::Bool(v) => Some(json!(v)),
            Self::Int { value, .. } | Self::IntChoice { value, .. } => Some(json!(value)),
            Self::Float { value, .. } => value.is_finite().then(|| json!(value)),
            Self::Vec2 { value, .. } => {
                value.iter().all(|c| c.is_finite()).then(|| json!(value))
            }
            Self::Vec3 { value, .. } => {
                value.iter().all(|c| c.is_finite()).then(|| json!(value))
            }
            Self::StringChoice { value, .. }
            | Self::File { value, .. }
            | Self::Text(value) => Some(json!(value)),
            Self::Action { .. } | Self::Display(_) => None,
        }
    }

    #[allow(clippy::cast_possible_truncation)]
    pub(crate) fn coerce_json(&self, raw: &Value) -> Option<Self> {
        match self {
            Self::Bool(_) => raw.as_bool().map(Self::Bool),
            Self::Int { .. } | Self::IntChoice { .. } => {
                let v = i32::try_from(raw.as_i64()?).ok()?;
                Some(Self::Int {
                    value: v,
                    range: None,
                })
            }
            Self::Float { .. } => {
                let v = raw.as_f64()? as f32;
                v.is_finite().then_some(Self::Float {
                    value: v,
                    range: None,
                })
            }
            Self::Vec2 { .. } => coerce_f32_array::<2>(raw).map(|value| Self::Vec2 {
                value,
                range: None,
            }),
            Self::Vec3 { .. } => coerce_f32_array::<3>(raw).map(|value| Self::Vec3 {
                value,
                range: None,
            }),
            Self::StringChoice { .. } | Self::File { .. } | Self::Text(_) => {
                Some(Self::Text(raw.as_str()?.to_owned()))
            }
            Self::Action { .. } | Self::Display(_) => None,
        }
    }
}

#[allow(clippy::cast_possible_truncation)]
fn coerce_f32_array<const N: usize>(raw: &Value) -> Option<[f32; N]> {
    let arr = raw.as_array()?;
    if arr.len() != N {
        return None;
    }
    let mut out = [0.0f32; N];
    for (slot, item) in out.iter_mut().zip(arr) {
        let v = item.as_f64()? as f32;
        if !v.is_finite() {
            return None;
        }
        *slot = v;
    }
    Some(out)
}

fn validate_int_range(value: i32, range: Option<(i32, i32)>) -> Result<(), SettingsError> {
    if let Some((lo, hi)) = range
        && (lo > hi || value < lo || value > hi)
    {
        return Err(SettingsError::OutOfRange);
    }
    Ok(())
}

fn validate_float(value: f32, range: Option<(f32, f32)>) -> Result<(), SettingsError> {
    let bounds = range.map(|(lo, hi)| ([lo], [hi]));
    validate_floats(&[value], bounds.as_ref())
}

fn validate_floats<const N: usize>(
    values: &[f32; N],
    range: Option<&([f32; N], [f32; N])>,
) -> Result<(), SettingsError> {
    for (idx, &v) in values.iter().enumerate() {
        if !v.is_finite() {
            return Err(SettingsError::OutOfRange);
        }
        if let Some((lo, hi)) = range {
            let (min, max) = (lo[idx], hi[idx]);
            if !min.is_finite() || !max.is_finite() || min > max || v < min || v > max {
                return Err(SettingsError::OutOfRange);
            }
        }
    }
    Ok(())
}

/// One registered setting row inside a module.
#[derive(Clone, Debug, PartialEq)]
pub struct Setting {
    /// Stable identifier unique within the module.
    pub id: String,
    /// Human-readable label shown in the settings UI.
    pub name: String,
    /// Optional longer description/tooltip.
    pub desc: String,
    /// Optional group heading within the module.
    pub group: String,
    /// Narrowest override scope this setting accepts.
    pub ceiling: ScopeLevel,
    /// Current global value and schema metadata (bounds/choices).
    pub value: SettingValue,
}

impl Setting {
    /// Constructs a global-scope row with no description or group heading.
    #[must_use]
    pub fn new(id: &str, name: &str, value: SettingValue) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            desc: String::new(),
            group: String::new(),
            ceiling: ScopeLevel::GLOBAL,
            value,
        }
    }

    /// Sets the user-facing description.
    #[must_use]
    pub fn desc(mut self, desc: &str) -> Self {
        desc.clone_into(&mut self.desc);
        self
    }

    /// Sets the UI group heading.
    #[must_use]
    pub fn group(mut self, group: &str) -> Self {
        group.clone_into(&mut self.group);
        self
    }

    /// Sets the narrowest override [`ScopeLevel`] accepted by this row.
    #[must_use]
    pub const fn ceiling(mut self, ceiling: ScopeLevel) -> Self {
        self.ceiling = ceiling;
        self
    }
}

/// Summary view of one registered settings module for UI presentation.
pub struct ModuleView<'a> {
    /// Unique module identifier.
    pub id: &'a str,
    /// Optional category name.
    pub category: Option<&'a str>,
    /// Human-readable module display name.
    pub display_name: &'a str,
    /// Registered rows in declaration order.
    pub rows: Vec<&'a Setting>,
}

/// Pending on-disk persistence action produced for one dirty module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModuleWrite {
    /// Write `json` to `<module>.json`.
    Write {
        /// Module identifier.
        module: String,
        /// Pretty-printed v2 JSON envelope.
        json: String,
    },
    /// Remove `<module>.json` because all values match defaults and no overrides remain.
    Remove {
        /// Module identifier.
        module: String,
    },
}
