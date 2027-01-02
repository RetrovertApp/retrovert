//! In-memory settings store with configurable override scopes, change tracking,
//! and v2 delta-only JSON persistence.
//!
//! Each settings module owns a table of typed rows with defaults and a
//! [`ScopeLevel`] ceiling. Values resolve from the narrowest matching override
//! scope down to global, and persist per module as deltas against defaults.

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde_json::{Map, Value, json};

use crate::types::{
    Layer, Lookup, ModuleSpec, ModuleView, ModuleWrite, ScopeLevel, Setting, SettingKey,
    SettingValue, SettingsError,
};

const ENVELOPE_VERSION: u64 = 2;
const LEGACY_ENVELOPE_VERSION: u64 = 1;

#[derive(Clone, Default)]
struct OverrideLayer {
    values: HashMap<String, SettingValue>,
    carried: HashMap<String, Value>,
}

impl OverrideLayer {
    fn is_empty(&self) -> bool {
        self.values.is_empty() && self.carried.is_empty()
    }

    fn serialize(&self) -> Option<Map<String, Value>> {
        let mut entries = Map::new();
        for (id, value) in &self.values {
            if let Some(raw) = value.to_json() {
                entries.insert(id.clone(), raw);
            }
        }
        for (id, raw) in &self.carried {
            entries.entry(id.clone()).or_insert_with(|| raw.clone());
        }
        (!entries.is_empty()).then_some(entries)
    }
}

struct RowEntry {
    setting: Setting,
    default: SettingValue,
}

struct Module {
    category: Option<String>,
    display_name: String,
    order: Vec<String>,
    rows: HashMap<String, RowEntry>,
    /// Override layers indexed by scope name (`scope -> key -> OverrideLayer`).
    overrides: HashMap<String, HashMap<String, OverrideLayer>>,
    /// Persisted override scopes not configured in this host, preserved for writeback.
    carried_scopes: HashMap<String, Value>,
    unregistered: HashMap<String, Value>,
    dirty: bool,
    revision: u64,
    changed: bool,
}

impl Module {
    fn new(category: Option<String>, display_name: String) -> Self {
        Self {
            category,
            display_name,
            order: Vec::new(),
            rows: HashMap::new(),
            overrides: HashMap::new(),
            carried_scopes: HashMap::new(),
            unregistered: HashMap::new(),
            dirty: false,
            revision: 0,
            changed: false,
        }
    }

    fn mark_mutated(&mut self, mark_dirty: bool) {
        self.revision = self.revision.wrapping_add(1);
        self.changed = true;
        if mark_dirty {
            self.dirty = true;
        }
    }

    fn write_layer(&mut self, id: &str, layer: Layer<'_>, value: SettingValue) -> bool {
        match layer {
            Layer::Global => self.write_global(id, value),
            Layer::Override { scope, key } => self.write_override(scope, key, id, value),
        }
    }

    fn write_global(&mut self, id: &str, value: SettingValue) -> bool {
        let Some(entry) = self.rows.get_mut(id) else {
            return false;
        };
        self.unregistered.remove(id);
        if entry.setting.value == value {
            return false;
        }
        entry.setting.value = value;
        true
    }

    fn override_layer_mut(&mut self, scope: &str, key: &str) -> &mut OverrideLayer {
        if !self.overrides.contains_key(scope) {
            self.overrides.insert(scope.to_owned(), HashMap::default());
        }
        let Some(scope_map) = self.overrides.get_mut(scope) else {
            unreachable!("scope inserted above");
        };
        if !scope_map.contains_key(key) {
            scope_map.insert(key.to_owned(), OverrideLayer::default());
        }
        let Some(layer) = scope_map.get_mut(key) else {
            unreachable!("layer key inserted above");
        };
        layer
    }

    fn write_override(&mut self, scope: &str, key: &str, id: &str, value: SettingValue) -> bool {
        let entry = self.override_layer_mut(scope, key);
        let cleared_carried = entry.carried.remove(id).is_some();
        if entry.values.get(id) == Some(&value) {
            return cleared_carried;
        }
        entry.values.insert(id.to_owned(), value);
        true
    }

    fn resolve_with_source<'a>(
        &'a self,
        id: &str,
        lookup: Lookup<'_>,
        scopes: &[String],
    ) -> Option<(&'a SettingValue, ScopeLevel)> {
        // Walk from narrowest scope (highest ScopeLevel) down to global.
        for (idx, scope_name) in scopes.iter().enumerate().rev() {
            if let Some(layer_key) = lookup.key_for(scope_name)
                && let Some(value) = self
                    .overrides
                    .get(scope_name)
                    .and_then(|layers| layers.get(layer_key))
                    .and_then(|layer| layer.values.get(id))
            {
                let level = u8::try_from(idx + 1).map_or(ScopeLevel(u8::MAX), ScopeLevel);
                return Some((value, level));
            }
        }
        self.rows
            .get(id)
            .map(|entry| (&entry.setting.value, ScopeLevel::GLOBAL))
    }

    fn view<'a>(&'a self, id: &'a str) -> ModuleView<'a> {
        let rows = self
            .order
            .iter()
            .filter_map(|k| self.rows.get(k).map(|e| &e.setting))
            .collect();
        ModuleView {
            id,
            category: self.category.as_deref(),
            display_name: self.display_name.as_str(),
            rows,
        }
    }

    fn build_delta(&self) -> Option<Map<String, Value>> {
        let mut map = Map::new();
        for id in &self.order {
            let Some(entry) = self.rows.get(id) else {
                continue;
            };
            if entry.setting.value != entry.default
                && let Some(val) = entry.setting.value.to_json()
            {
                map.insert(id.clone(), val);
            }
        }
        for (id, raw) in &self.unregistered {
            map.entry(id.clone()).or_insert_with(|| raw.clone());
        }
        (!map.is_empty()).then_some(map)
    }

    fn build_overrides(&self, scopes: &[String]) -> Option<Map<String, Value>> {
        let mut root = Map::new();
        for scope_name in scopes {
            if let Some(scope_obj) = self.build_scope_overrides(scope_name) {
                root.insert(scope_name.clone(), Value::Object(scope_obj));
            }
        }
        for (scope_name, raw) in &self.carried_scopes {
            root.entry(scope_name.clone()).or_insert_with(|| raw.clone());
        }
        (!root.is_empty()).then_some(root)
    }

    fn build_scope_overrides(&self, scope_name: &str) -> Option<Map<String, Value>> {
        let layers = self.overrides.get(scope_name)?;
        let mut out = Map::new();
        for (layer_key, layer) in layers {
            if let Some(entries) = layer.serialize() {
                out.insert(layer_key.clone(), Value::Object(entries));
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn build_write(&self, module: &str, scopes: &[String]) -> ModuleWrite {
        let delta = self.build_delta();
        let overrides = self.build_overrides(scopes);
        if delta.is_none() && overrides.is_none() {
            return ModuleWrite::Remove {
                module: module.to_owned(),
            };
        }
        let mut root = json!({
            "version": ENVELOPE_VERSION,
            "settings": Value::Object(delta.unwrap_or_default()),
        });
        if let Some(overrides) = overrides {
            root["overrides"] = Value::Object(overrides);
        }
        let json = serde_json::to_string_pretty(&root).unwrap_or_else(|_| "{}".to_owned());
        ModuleWrite::Write {
            module: module.to_owned(),
            json,
        }
    }
}

fn is_valid_module_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && !id.contains('\\')
        && !id.contains('\0')
        && !id.contains("..")
}

fn build_module(spec: &ModuleSpec<'_>) -> Result<Module, SettingsError> {
    if !is_valid_module_id(spec.id) {
        return Err(SettingsError::InvalidId);
    }
    let mut module = Module::new(
        spec.category.map(str::to_owned),
        spec.display_name.to_owned(),
    );
    for row in spec.rows {
        if row.id.is_empty() {
            return Err(SettingsError::InvalidId);
        }
        if module.rows.contains_key(&row.id) {
            return Err(SettingsError::DuplicatedId);
        }
        row.value.validate_schema()?;
        module.order.push(row.id.clone());
        module.rows.insert(
            row.id.clone(),
            RowEntry {
                default: row.value.clone(),
                setting: row.clone(),
            },
        );
    }
    Ok(module)
}

fn parse_envelope(root: &Value) -> Option<(u64, &Map<String, Value>)> {
    let version = root.get("version").and_then(Value::as_u64)?;
    if version != ENVELOPE_VERSION && version != LEGACY_ENVELOPE_VERSION {
        return None;
    }
    let settings = root.get("settings").and_then(Value::as_object)?;
    Some((version, settings))
}

/// In-memory store of all registered settings modules and their override layers.
#[derive(Default)]
pub struct SettingsStore {
    scopes: Vec<String>,
    order: Vec<String>,
    modules: HashMap<String, Module>,
}

impl fmt::Debug for SettingsStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsStore")
            .field("scopes", &self.scopes)
            .field("modules", &self.order)
            .finish()
    }
}

impl SettingsStore {
    /// Creates a global-only settings store with no override scopes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a settings store with ordered override scope names, widest first
    /// (e.g. `&["ext"]` or `&["system", "game"]`).
    #[must_use]
    pub fn with_scopes(scopes: &[&str]) -> Self {
        Self {
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            order: Vec::new(),
            modules: HashMap::new(),
        }
    }

    /// Returns the configured override scope names in widest-to-narrowest order.
    #[must_use]
    pub fn scopes(&self) -> &[String] {
        &self.scopes
    }

    /// Returns the [`ScopeLevel`] for a configured override scope name.
    #[must_use]
    pub fn scope_level(&self, scope: &str) -> Option<ScopeLevel> {
        scope_level_in(&self.scopes, scope)
    }

    /// Registers a settings module and its default rows. Re-registering an
    /// existing module leaves it unchanged.
    pub fn register_module(&mut self, spec: ModuleSpec<'_>) -> Result<(), SettingsError> {
        if self.modules.contains_key(spec.id) {
            return Ok(());
        }
        let module = build_module(&spec)?;
        self.order.push(spec.id.to_owned());
        self.modules.insert(spec.id.to_owned(), module);
        Ok(())
    }

    /// Registers or replaces a transient settings module, discarding any
    /// previous rows for `spec.id` while preserving a monotonic revision counter.
    pub fn replace_module(&mut self, spec: ModuleSpec<'_>) -> Result<(), SettingsError> {
        let mut module = build_module(&spec)?;
        if let Some(prev) = self.modules.get(spec.id) {
            module.revision = prev.revision.wrapping_add(1);
            module.changed = true;
        } else {
            self.order.push(spec.id.to_owned());
        }
        self.modules.insert(spec.id.to_owned(), module);
        Ok(())
    }

    /// Registers or updates an existing module's schema while preserving
    /// still-valid customized values and overrides without marking the module
    /// dirty or emitting a change notification.
    ///
    /// Returns `Ok(true)` when the module was inserted or its schema changed.
    pub fn sync_module(&mut self, spec: ModuleSpec<'_>) -> Result<bool, SettingsError> {
        let mut next = build_module(&spec)?;
        let Some(prev) = self.modules.get(spec.id) else {
            self.order.push(spec.id.to_owned());
            self.modules.insert(spec.id.to_owned(), next);
            return Ok(true);
        };
        if same_module_schema(prev, &next) {
            return Ok(false);
        }
        for (id, entry) in &mut next.rows {
            if let Some(prev_entry) = prev.rows.get(id)
                && prev_entry.setting.value != prev_entry.default
            {
                // Hosts such as retrovert-host report current (restored) values
                // rather than declared defaults; avoid promoting a customized
                // value into the new default across a schema sync.
                if entry.default.same_value(&prev_entry.setting.value)
                    && let Ok(prev_default) = entry.default.validated(&prev_entry.default)
                {
                    entry.default = prev_default;
                }
                if let Ok(candidate) = entry.default.validated(&prev_entry.setting.value) {
                    entry.setting.value = candidate;
                }
            }
        }
        for (scope_name, layers) in &prev.overrides {
            let Some(level) = self.scope_level(scope_name) else {
                continue;
            };
            for (layer_key, layer) in layers {
                for (id, val) in &layer.values {
                    if let Some(entry) = next.rows.get(id)
                        && level <= entry.setting.ceiling
                        && let Ok(candidate) = entry.default.validated(val)
                    {
                        next.write_override(scope_name, layer_key, id, candidate);
                    }
                }
                for (id, raw) in &layer.carried {
                    next.override_layer_mut(scope_name, layer_key)
                        .carried
                        .insert(id.clone(), raw.clone());
                }
            }
        }
        next.carried_scopes.clone_from(&prev.carried_scopes);
        next.unregistered.clone_from(&prev.unregistered);
        next.revision = prev.revision.wrapping_add(1);
        next.changed = false;
        next.dirty = prev.dirty;
        self.modules.insert(spec.id.to_owned(), next);
        Ok(true)
    }

    /// Removes a registered module and its overrides. Returns `true` when present.
    pub fn remove_module(&mut self, module: &str) -> bool {
        if self.modules.remove(module).is_none() {
            return false;
        }
        self.order.retain(|id| id != module);
        true
    }

    /// Marks an existing module dirty so the next save pass writes or removes its file.
    pub fn mark_dirty(&mut self, module: &str) {
        if let Some(m) = self.modules.get_mut(module) {
            m.dirty = true;
        }
    }

    /// Mirrors overrides for `scope` from `from_key` to `to_key` within `module`,
    /// removing `to_key`'s overrides when `from_key` has none.
    pub fn copy_overrides(&mut self, module: &str, scope: &str, from_key: &str, to_key: &str) {
        if from_key == to_key || self.scope_level(scope).is_none() {
            return;
        }
        let Some(m) = self.modules.get_mut(module) else {
            return;
        };
        let Some(scope_map) = m.overrides.get_mut(scope) else {
            return;
        };
        let changed = match scope_map.get(from_key).cloned() {
            Some(layer) if !layer.is_empty() => {
                scope_map.insert(to_key.to_owned(), layer);
                true
            }
            _ => scope_map.remove(to_key).is_some(),
        };
        if changed {
            m.mark_mutated(true);
        }
    }

    /// Names of every registered module in registration order.
    #[must_use]
    pub fn module_names(&self) -> Vec<String> {
        self.order.clone()
    }

    /// Distinct non-`None` category names in first-seen registration order.
    #[must_use]
    pub fn categories(&self) -> Vec<&str> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for id in &self.order {
            if let Some(cat) = self.modules.get(id).and_then(|m| m.category.as_deref())
                && seen.insert(cat)
            {
                out.push(cat);
            }
        }
        out
    }

    /// Registered modules belonging to `category`, in registration order.
    #[must_use]
    pub fn modules_in(&self, category: &str) -> Vec<ModuleView<'_>> {
        self.order
            .iter()
            .filter_map(|id| {
                let m = self.modules.get(id)?;
                (m.category.as_deref() == Some(category)).then(|| m.view(id))
            })
            .collect()
    }

    /// All registered modules in registration order.
    #[must_use]
    pub fn all_modules(&self) -> Vec<ModuleView<'_>> {
        self.order
            .iter()
            .filter_map(|id| self.modules.get(id).map(|m| m.view(id)))
            .collect()
    }

    /// View of a single registered module by id.
    #[must_use]
    pub fn module_view(&self, module: &str) -> Option<ModuleView<'_>> {
        let (id, m) = self.modules.get_key_value(module)?;
        Some(m.view(id))
    }

    /// Monotonic revision counter for `module`, incremented on every effective change.
    #[must_use]
    pub fn module_revision(&self, module: &str) -> Option<u64> {
        self.modules.get(module).map(|m| m.revision)
    }

    /// Drains and returns the ids of all modules whose values changed since the
    /// last call, in registration order.
    pub fn take_changed_modules(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        for id in &self.order {
            if let Some(m) = self.modules.get_mut(id)
                && m.changed
            {
                m.changed = false;
                out.push(id.clone());
            }
        }
        out
    }

    /// Writes a setting value at `layer`, validating type, bounds, and scope ceiling.
    pub fn set_at(
        &mut self,
        key: SettingKey<'_>,
        layer: Layer<'_>,
        incoming: &SettingValue,
    ) -> Result<(), SettingsError> {
        let target_level = match layer {
            Layer::Global => ScopeLevel::GLOBAL,
            Layer::Override { scope, .. } => self
                .scope_level(scope)
                .ok_or(SettingsError::UnknownScope)?,
        };

        let m = self
            .modules
            .get_mut(key.module)
            .ok_or(SettingsError::ModuleNotFound)?;
        let entry = m.rows.get(key.id).ok_or(SettingsError::NotFound)?;
        if target_level > entry.setting.ceiling {
            return Err(SettingsError::ScopeAboveCeiling);
        }

        let validated = entry.setting.value.validated(incoming)?;

        if m.write_layer(key.id, layer, validated) {
            m.mark_mutated(true);
        }
        Ok(())
    }

    /// Resets a single setting to its default (at `Layer::Global`) or removes
    /// its override (at `Layer::Override`).
    pub fn reset_at(&mut self, key: SettingKey<'_>, layer: Layer<'_>) {
        match layer {
            Layer::Global => {
                let Some(m) = self.modules.get_mut(key.module) else {
                    return;
                };
                let Some(default) = m.rows.get(key.id).map(|e| e.default.clone()) else {
                    return;
                };
                let cleared_carried = m.unregistered.remove(key.id).is_some();
                if m.write_global(key.id, default) || cleared_carried {
                    m.mark_mutated(true);
                }
            }
            Layer::Override { scope, key: lkey } => {
                self.edit_override_layer(key.module, scope, lkey, |target| {
                    let removed_value = target.values.remove(key.id).is_some();
                    let removed_carried = target.carried.remove(key.id).is_some();
                    removed_value || removed_carried
                });
            }
        }
    }

    /// Resets every registered setting in `module` to default (at `Layer::Global`)
    /// or removes every override at `Layer::Override`.
    pub fn reset_all_at(&mut self, module: &str, layer: Layer<'_>) {
        match layer {
            Layer::Global => {
                let Some(m) = self.modules.get_mut(module) else {
                    return;
                };
                let mut changed = false;
                for (id, entry) in &mut m.rows {
                    if m.unregistered.remove(id).is_some() {
                        changed = true;
                    }
                    if entry.setting.value != entry.default {
                        entry.setting.value = entry.default.clone();
                        changed = true;
                    }
                }
                if changed {
                    m.mark_mutated(true);
                }
            }
            Layer::Override { scope, key: lkey } => {
                self.edit_override_layer(module, scope, lkey, |target| {
                    let had_values = !target.values.is_empty();
                    let had_carried = !target.carried.is_empty();
                    target.values.clear();
                    target.carried.clear();
                    had_values || had_carried
                });
            }
        }
    }

    fn edit_override_layer(
        &mut self,
        module: &str,
        scope: &str,
        layer_key: &str,
        edit: impl FnOnce(&mut OverrideLayer) -> bool,
    ) {
        let Some(m) = self.modules.get_mut(module) else {
            return;
        };
        let Some(layers) = m.overrides.get_mut(scope) else {
            return;
        };
        let Some(target) = layers.get_mut(layer_key) else {
            return;
        };
        let changed = edit(target);
        if target.is_empty() {
            layers.remove(layer_key);
        }
        if changed {
            m.mark_mutated(true);
        }
    }

    /// Resolves the effective value of `key` and the [`ScopeLevel`] it came from.
    #[must_use]
    pub fn resolve_with_source(
        &self,
        key: SettingKey<'_>,
        lookup: Lookup<'_>,
    ) -> Option<(&SettingValue, ScopeLevel)> {
        self.modules
            .get(key.module)?
            .resolve_with_source(key.id, lookup, &self.scopes)
    }

    /// Resolves the effective value of `key` for `lookup`.
    #[must_use]
    pub fn resolve(&self, key: SettingKey<'_>, lookup: Lookup<'_>) -> Option<&SettingValue> {
        self.resolve_with_source(key, lookup)
            .map(|(value, _)| value)
    }

    /// Convenience `bool` lookup resolved through `lookup`.
    #[must_use]
    pub fn get_bool(&self, key: SettingKey<'_>, lookup: Lookup<'_>) -> Option<bool> {
        self.resolve(key, lookup)?.as_bool()
    }

    /// Convenience `i32` lookup resolved through `lookup`.
    #[must_use]
    pub fn get_i32(&self, key: SettingKey<'_>, lookup: Lookup<'_>) -> Option<i32> {
        self.resolve(key, lookup)?.as_i32()
    }

    /// Convenience `f32` lookup resolved through `lookup`.
    #[must_use]
    pub fn get_f32(&self, key: SettingKey<'_>, lookup: Lookup<'_>) -> Option<f32> {
        self.resolve(key, lookup)?.as_f32()
    }

    /// Convenience `[f32; 2]` lookup resolved through `lookup`.
    #[must_use]
    pub fn get_vec2(&self, key: SettingKey<'_>, lookup: Lookup<'_>) -> Option<[f32; 2]> {
        self.resolve(key, lookup)?.as_vec2()
    }

    /// Convenience `[f32; 3]` lookup resolved through `lookup`.
    #[must_use]
    pub fn get_vec3(&self, key: SettingKey<'_>, lookup: Lookup<'_>) -> Option<[f32; 3]> {
        self.resolve(key, lookup)?.as_vec3()
    }

    /// Convenience `&str` lookup resolved through `lookup`.
    #[must_use]
    pub fn get_str(&self, key: SettingKey<'_>, lookup: Lookup<'_>) -> Option<&str> {
        self.resolve(key, lookup)?.as_str()
    }

    /// Whether any module holds unsaved changes.
    #[must_use]
    pub fn has_dirty(&self) -> bool {
        self.modules.values().any(|m| m.dirty)
    }

    /// Serializes every dirty module and clears its dirty flag.
    pub fn take_dirty_writes(&mut self) -> Vec<ModuleWrite> {
        let mut writes = Vec::new();
        for id in &self.order {
            let Some(m) = self.modules.get_mut(id) else {
                continue;
            };
            if m.dirty {
                writes.push(m.build_write(id, &self.scopes));
                m.dirty = false;
            }
        }
        writes
    }

    /// Applies a parsed on-disk JSON envelope to `module`. Returns `true` when
    /// the document version and structure were accepted. Preserves any prior
    /// dirty flag on `module` (entries present in `root` overwrite matching keys).
    pub fn apply_loaded(&mut self, module: &str, root: &Value) -> bool {
        let Some((version, settings)) = parse_envelope(root) else {
            return false;
        };
        let Some(m) = self.modules.get_mut(module) else {
            return false;
        };
        for (id, raw) in settings {
            apply_json_entry(m, id, Layer::Global, raw);
        }
        if version == ENVELOPE_VERSION
            && let Some(overrides) = root.get("overrides").and_then(Value::as_object)
        {
            for (scope_name, scope_val) in overrides {
                let Some(target_level) = scope_level_in(&self.scopes, scope_name) else {
                    m.carried_scopes
                        .insert(scope_name.clone(), scope_val.clone());
                    continue;
                };
                let Some(layers) = scope_val.as_object() else {
                    continue;
                };
                for (layer_key, entries) in layers {
                    let Some(entries) = entries.as_object() else {
                        continue;
                    };
                    for (id, raw) in entries {
                        let ceiling = m.rows.get(id).map(|e| e.setting.ceiling);
                        if ceiling.is_some_and(|max| target_level <= max) {
                            apply_json_entry(
                                m,
                                id,
                                Layer::Override {
                                    scope: scope_name,
                                    key: layer_key,
                                },
                                raw,
                            );
                        } else {
                            m.override_layer_mut(scope_name, layer_key)
                                .carried
                                .insert(id.clone(), raw.clone());
                        }
                    }
                }
            }
        }
        true
    }
}

fn same_module_schema(a: &Module, b: &Module) -> bool {
    if a.category != b.category || a.display_name != b.display_name || a.order != b.order {
        return false;
    }
    a.order.iter().all(|id| {
        let (Some(ea), Some(eb)) = (a.rows.get(id), b.rows.get(id)) else {
            return false;
        };
        ea.setting.name == eb.setting.name
            && ea.setting.desc == eb.setting.desc
            && ea.setting.group == eb.setting.group
            && ea.setting.ceiling == eb.setting.ceiling
            && ea.default == eb.default
    })
}

fn scope_level_in(scopes: &[String], scope: &str) -> Option<ScopeLevel> {
    let idx = scopes.iter().position(|s| s == scope)?;
    u8::try_from(idx + 1).ok().map(ScopeLevel)
}

fn apply_json_entry(m: &mut Module, id: &str, layer: Layer<'_>, raw: &Value) {
    let validated = m.rows.get(id).and_then(|entry| {
        let coerced = entry.setting.value.coerce_json(raw)?;
        entry.setting.value.validated(&coerced).ok()
    });
    let Some(validated) = validated else {
        match layer {
            Layer::Global => {
                m.unregistered.insert(id.to_owned(), raw.clone());
            }
            Layer::Override { scope, key } => {
                m.override_layer_mut(scope, key)
                    .carried
                    .insert(id.to_owned(), raw.clone());
            }
        }
        return;
    };
    if m.write_layer(id, layer, validated) {
        m.mark_mutated(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scopes_store(scopes: &[&str]) -> SettingsStore {
        let mut store = SettingsStore::with_scopes(scopes);
        let rows = sample_rows();
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "scopes",
                category: Some("Plugins"),
                display_name: "Scopes",
                rows: &rows,
            }),
            Ok(())
        );
        store
    }

    fn sample_rows() -> Vec<Setting> {
        vec![
            Setting::new("enabled", "Enabled", SettingValue::Bool(true)),
            Setting::new(
                "voices",
                "Visible Voices",
                SettingValue::Int {
                    value: 4,
                    range: Some((1, 8)),
                },
            )
            .ceiling(ScopeLevel(1)),
            Setting::new(
                "trace_width",
                "Trace Width",
                SettingValue::Float {
                    value: 1.8,
                    range: Some((0.5, 4.0)),
                },
            ),
            Setting::new(
                "offset",
                "Offset",
                SettingValue::Vec2 {
                    value: [0.0, 0.0],
                    range: Some(([-10.0, -10.0], [10.0, 10.0])),
                },
            ),
            Setting::new(
                "tint",
                "Tint RGB",
                SettingValue::Vec3 {
                    value: [1.0, 0.5, 0.25],
                    range: Some(([0.0, 0.0, 0.0], [1.0, 1.0, 1.0])),
                },
            ),
            Setting::new(
                "mode",
                "Mode",
                SettingValue::StringChoice {
                    value: "line".to_owned(),
                    choices: vec![
                        ("Line".to_owned(), "line".to_owned()),
                        ("Filled".to_owned(), "filled".to_owned()),
                    ],
                },
            )
            .ceiling(ScopeLevel(2)),
        ]
    }

    #[test]
    fn float_vec2_vec3_validation_rejects_invalid_values() {
        let mut store = scopes_store(&["system", "game"]);

        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "trace_width"),
                Layer::Global,
                &SettingValue::Float {
                    value: 9.0,
                    range: None,
                },
            ),
            Err(SettingsError::OutOfRange)
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "trace_width"),
                Layer::Global,
                &SettingValue::Float {
                    value: f32::NAN,
                    range: None,
                },
            ),
            Err(SettingsError::OutOfRange)
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "tint"),
                Layer::Global,
                &SettingValue::Vec3 {
                    value: [0.5, 1.5, 0.0],
                    range: None,
                },
            ),
            Err(SettingsError::OutOfRange)
        );
    }

    #[test]
    fn float_vec2_vec3_persistence_roundtrip() {
        let mut store = scopes_store(&["system", "game"]);

        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "trace_width"),
                Layer::Global,
                &SettingValue::Float {
                    value: 2.5,
                    range: None,
                },
            ),
            Ok(())
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "offset"),
                Layer::Global,
                &SettingValue::Vec2 {
                    value: [1.5, -2.5],
                    range: None,
                },
            ),
            Ok(())
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "tint"),
                Layer::Global,
                &SettingValue::Vec3 {
                    value: [0.2, 0.4, 0.8],
                    range: None,
                },
            ),
            Ok(())
        );
        assert_eq!(
            store.get_f32(SettingKey::new("scopes", "trace_width"), Lookup::GLOBAL),
            Some(2.5)
        );
        assert_eq!(
            store.get_vec2(SettingKey::new("scopes", "offset"), Lookup::GLOBAL),
            Some([1.5, -2.5])
        );
        assert_eq!(
            store.get_vec3(SettingKey::new("scopes", "tint"), Lookup::GLOBAL),
            Some([0.2, 0.4, 0.8])
        );
        assert_eq!(store.take_changed_modules(), vec!["scopes".to_owned()]);
        assert_eq!(store.take_changed_modules(), Vec::<String>::new());

        let writes = store.take_dirty_writes();
        assert_eq!(writes.len(), 1);
        let ModuleWrite::Write { module, json } = &writes[0] else {
            panic!("expected Write");
        };
        assert_eq!(module, "scopes");

        let mut reloaded = scopes_store(&["system", "game"]);
        let parsed: Value = serde_json::from_str(json).unwrap_or(Value::Null);
        assert!(reloaded.apply_loaded("scopes", &parsed));
        assert_eq!(
            reloaded.get_f32(SettingKey::new("scopes", "trace_width"), Lookup::GLOBAL),
            Some(2.5)
        );
        assert_eq!(
            reloaded.get_vec2(SettingKey::new("scopes", "offset"), Lookup::GLOBAL),
            Some([1.5, -2.5])
        );
        assert_eq!(
            reloaded.get_vec3(SettingKey::new("scopes", "tint"), Lookup::GLOBAL),
            Some([0.2, 0.4, 0.8])
        );
        assert!(!reloaded.has_dirty());
        assert_eq!(reloaded.take_changed_modules(), vec!["scopes".to_owned()]);
    }

    #[test]
    fn ordered_scopes_resolve_narrowest_first_and_respect_ceiling() {
        let mut store = scopes_store(&["system", "game"]);

        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "voices"),
                Layer::override_at("game", "turrican"),
                &SettingValue::Int {
                    value: 6,
                    range: None,
                },
            ),
            Err(SettingsError::ScopeAboveCeiling)
        );

        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "mode"),
                Layer::override_at("system", "amiga"),
                &SettingValue::StringChoice {
                    value: "filled".to_owned(),
                    choices: Vec::new(),
                },
            ),
            Ok(())
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "mode"),
                Layer::override_at("game", "turrican"),
                &SettingValue::StringChoice {
                    value: "line".to_owned(),
                    choices: Vec::new(),
                },
            ),
            Ok(())
        );

        assert_eq!(
            store.get_str(
                SettingKey::new("scopes", "mode"),
                Lookup::new(&[("system", "amiga")]),
            ),
            Some("filled")
        );
        assert_eq!(
            store.get_str(
                SettingKey::new("scopes", "mode"),
                Lookup::new(&[("system", "amiga"), ("game", "turrican")]),
            ),
            Some("line")
        );

        // Resetting back to defaults emits ModuleWrite::Remove.
        store.reset_all_at("scopes", Layer::override_at("system", "amiga"));
        store.reset_all_at("scopes", Layer::override_at("game", "turrican"));
        let writes = store.take_dirty_writes();
        assert_eq!(
            writes,
            vec![ModuleWrite::Remove {
                module: "scopes".to_owned()
            }]
        );
    }

    #[test]
    fn registration_rejects_invalid_ranges_defaults_and_ids() {
        let mut store = SettingsStore::new();

        // Invalid module id (empty or traversal).
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "../escape",
                category: None,
                display_name: "Bad",
                rows: &[],
            }),
            Err(SettingsError::InvalidId)
        );
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "",
                category: None,
                display_name: "Bad",
                rows: &[],
            }),
            Err(SettingsError::InvalidId)
        );

        // Inverted int range.
        let bad_int = [Setting::new(
            "x",
            "X",
            SettingValue::Int {
                value: 5,
                range: Some((10, 0)),
            },
        )];
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "m1",
                category: None,
                display_name: "M1",
                rows: &bad_int,
            }),
            Err(SettingsError::OutOfRange)
        );

        // NaN float range or default.
        let bad_float = [Setting::new(
            "f",
            "F",
            SettingValue::Float {
                value: 0.5,
                range: Some((f32::NAN, 1.0)),
            },
        )];
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "m2",
                category: None,
                display_name: "M2",
                rows: &bad_float,
            }),
            Err(SettingsError::OutOfRange)
        );

        // Default not in choices.
        let bad_choice = [Setting::new(
            "c",
            "C",
            SettingValue::IntChoice {
                value: 99,
                choices: vec![("A".to_owned(), 1)],
            },
        )];
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "m3",
                category: None,
                display_name: "M3",
                rows: &bad_choice,
            }),
            Err(SettingsError::OutOfRange)
        );

        // Duplicate id.
        let dup = [
            Setting::new("a", "A", SettingValue::Bool(true)),
            Setting::new("a", "A2", SettingValue::Bool(false)),
        ];
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "m4",
                category: None,
                display_name: "M4",
                rows: &dup,
            }),
            Err(SettingsError::DuplicatedId)
        );
        assert_eq!(store.module_names(), Vec::<String>::new());
    }

    #[test]
    fn apply_loaded_preserves_dirty_unregistered_and_unconfigured_scopes() {
        let mut store = scopes_store(&["ext"]);

        // Edit one setting before loading so the module is dirty.
        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "enabled"),
                Layer::Global,
                &SettingValue::Bool(false),
            ),
            Ok(())
        );
        assert!(store.has_dirty());

        // Load a v2 envelope containing an unknown key and an unconfigured "system" scope.
        let env = json!({
            "version": 2,
            "settings": { "future_key": 42 },
            "overrides": {
                "system": { "amiga": { "mode": "filled" } }
            }
        });
        assert!(store.apply_loaded("scopes", &env));
        assert!(store.has_dirty());
        assert_eq!(
            store.get_bool(SettingKey::new("scopes", "enabled"), Lookup::GLOBAL),
            Some(false)
        );

        // Reset the edited global key back to default: writeback must still preserve
        // `future_key` and `overrides.system` instead of emitting `Remove`.
        store.reset_at(SettingKey::new("scopes", "enabled"), Layer::Global);
        let writes = store.take_dirty_writes();
        assert_eq!(writes.len(), 1);
        let ModuleWrite::Write { json, .. } = &writes[0] else {
            panic!("expected Write preserving carried scopes and keys");
        };
        let parsed: Value = serde_json::from_str(json).unwrap_or(Value::Null);
        assert_eq!(parsed["settings"]["future_key"], json!(42));
        assert_eq!(parsed["overrides"]["system"]["amiga"]["mode"], json!("filled"));

        // Invalid envelope versions are rejected; legacy v1 envelopes are accepted.
        assert!(!store.apply_loaded("scopes", &json!({ "version": 99, "settings": {} })));
        assert!(store.apply_loaded("scopes", &json!({ "version": 1, "settings": { "enabled": false } })));
        assert_eq!(
            store.get_bool(SettingKey::new("scopes", "enabled"), Lookup::GLOBAL),
            Some(false)
        );
    }

    #[test]
    fn replace_module_and_copy_overrides_and_error_codes() {
        let mut store = scopes_store(&["ext"]);

        // Error codes.
        assert_eq!(
            store.set_at(
                SettingKey::new("missing", "enabled"),
                Layer::Global,
                &SettingValue::Bool(true),
            ),
            Err(SettingsError::ModuleNotFound)
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "enabled"),
                Layer::Global,
                &SettingValue::Int {
                    value: 1,
                    range: None,
                },
            ),
            Err(SettingsError::WrongType)
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "voices"),
                Layer::override_at("unknown_scope", "k"),
                &SettingValue::Int {
                    value: 2,
                    range: None,
                },
            ),
            Err(SettingsError::UnknownScope)
        );

        // copy_overrides + reset_at.
        assert_eq!(
            store.set_at(
                SettingKey::new("scopes", "voices"),
                Layer::override_at("ext", "mod"),
                &SettingValue::Int {
                    value: 6,
                    range: None,
                },
            ),
            Ok(())
        );
        store.copy_overrides("scopes", "ext", "mod", "xm");
        assert_eq!(
            store.get_i32(
                SettingKey::new("scopes", "voices"),
                Lookup::new(&[("ext", "xm")]),
            ),
            Some(6)
        );
        store.reset_at(
            SettingKey::new("scopes", "voices"),
            Layer::override_at("ext", "xm"),
        );
        assert_eq!(
            store.get_i32(
                SettingKey::new("scopes", "voices"),
                Lookup::new(&[("ext", "xm")]),
            ),
            Some(4)
        );

        // replace_module preserves monotonic revision and marks module changed.
        let rev_before = store.module_revision("scopes").unwrap_or(0);
        let _ = store.take_changed_modules();
        assert_eq!(
            store.replace_module(ModuleSpec {
                id: "scopes",
                category: Some("Plugins"),
                display_name: "Scopes v2",
                rows: &sample_rows(),
            }),
            Ok(())
        );
        assert!(store.module_revision("scopes").unwrap_or(0) > rev_before);
        assert_eq!(store.take_changed_modules(), vec!["scopes".to_owned()]);
    }

    #[test]
    fn sync_module_and_remove_module_preserve_valid_values_without_dirtying() {
        let mut store = SettingsStore::with_scopes(&["ext"]);
        let rows = sample_rows();
        assert_eq!(
            store.sync_module(ModuleSpec {
                id: "libopenmpt",
                category: Some("Playback Plugins"),
                display_name: "libopenmpt",
                rows: &rows,
            }),
            Ok(true)
        );
        // Same schema is a no-op.
        assert_eq!(
            store.sync_module(ModuleSpec {
                id: "libopenmpt",
                category: Some("Playback Plugins"),
                display_name: "libopenmpt",
                rows: &rows,
            }),
            Ok(false)
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("libopenmpt", "voices"),
                Layer::Global,
                &SettingValue::Int {
                    value: 6,
                    range: None,
                },
            ),
            Ok(())
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("libopenmpt", "voices"),
                Layer::override_at("ext", "mod"),
                &SettingValue::Int {
                    value: 3,
                    range: None,
                },
            ),
            Ok(())
        );
        let _ = store.take_changed_modules();

        // Narrow range rejects old global value 6 -> resets to default 4,
        // while override 3 stays valid, and unsaved dirty/carried state survives.
        let updated_rows = [Setting::new(
            "voices",
            "Visible Voices",
            SettingValue::Int {
                value: 4,
                range: Some((1, 5)),
            },
        )
        .ceiling(ScopeLevel(1))];
        assert!(store.has_dirty());
        assert_eq!(
            store.sync_module(ModuleSpec {
                id: "libopenmpt",
                category: Some("Playback Plugins"),
                display_name: "libopenmpt",
                rows: &updated_rows,
            }),
            Ok(true)
        );
        assert!(store.has_dirty());
        assert_eq!(store.take_changed_modules(), [] as [String; 0]);
        assert_eq!(
            store.get_i32(SettingKey::new("libopenmpt", "voices"), Lookup::GLOBAL),
            Some(4)
        );
        assert_eq!(
            store.get_i32(
                SettingKey::new("libopenmpt", "voices"),
                Lookup::new(&[("ext", "mod")]),
            ),
            Some(3)
        );

        assert!(store.remove_module("libopenmpt"));
        assert!(!store.remove_module("libopenmpt"));
        assert!(store.module_view("libopenmpt").is_none());
    }

    #[test]
    fn sync_module_keeps_declared_default_when_host_reports_customized_value() {
        let mut store = SettingsStore::with_scopes(&["ext"]);
        let initial = [Setting::new(
            "voices",
            "Visible Voices",
            SettingValue::Int {
                value: 4,
                range: Some((1, 5)),
            },
        )
        .ceiling(ScopeLevel(1))];
        assert_eq!(
            store.sync_module(ModuleSpec {
                id: "libopenmpt",
                category: Some("Playback Plugins"),
                display_name: "libopenmpt",
                rows: &initial,
            }),
            Ok(true)
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("libopenmpt", "voices"),
                Layer::Global,
                &SettingValue::Int {
                    value: 3,
                    range: None,
                },
            ),
            Ok(())
        );
        let restored = [Setting::new(
            "voices",
            "Visible Voices",
            SettingValue::Int {
                value: 3,
                range: Some((1, 5)),
            },
        )
        .ceiling(ScopeLevel(1))];
        assert_eq!(
            store.sync_module(ModuleSpec {
                id: "libopenmpt",
                category: Some("Playback Plugins"),
                display_name: "libopenmpt",
                rows: &restored,
            }),
            Ok(true)
        );
        store.reset_at(SettingKey::new("libopenmpt", "voices"), Layer::Global);
        assert_eq!(
            store.get_i32(SettingKey::new("libopenmpt", "voices"), Lookup::GLOBAL),
            Some(4)
        );
    }

    #[test]
    fn apply_loaded_preserves_rejected_registered_values_in_delta() {
        let mut store = SettingsStore::new();
        let rows = [Setting::new(
            "voices",
            "Voices",
            SettingValue::Int {
                value: 4,
                range: Some((1, 8)),
            },
        )];
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "m",
                category: None,
                display_name: "M",
                rows: &rows,
            }),
            Ok(())
        );
        let doc = json!({
            "version": 2,
            "settings": { "voices": 99 }
        });
        assert!(store.apply_loaded("m", &doc));
        assert_eq!(
            store.get_i32(SettingKey::new("m", "voices"), Lookup::GLOBAL),
            Some(4)
        );
        store.mark_dirty("m");
        let writes = store.take_dirty_writes();
        assert_eq!(writes.len(), 1);
        match &writes[0] {
            ModuleWrite::Write { json, .. } => assert!(json.contains("\"voices\": 99")),
            ModuleWrite::Remove { .. } => panic!("expected rejected value to be preserved"),
        }

        // Explicitly resetting clears the rejected value so it is not re-emitted.
        store.reset_at(SettingKey::new("m", "voices"), Layer::Global);
        let writes = store.take_dirty_writes();
        assert_eq!(writes, vec![ModuleWrite::Remove { module: "m".to_owned() }]);
    }

    #[test]
    fn sync_module_retains_default_when_range_widens_and_override_carried_roundtrips() {
        let mut store = SettingsStore::with_scopes(&["ext"]);
        let initial = [Setting::new(
            "voices",
            "Voices",
            SettingValue::Int {
                value: 4,
                range: Some((1, 5)),
            },
        )
        .ceiling(ScopeLevel(1))];
        assert_eq!(
            store.register_module(ModuleSpec {
                id: "m",
                category: None,
                display_name: "M",
                rows: &initial,
            }),
            Ok(())
        );
        assert_eq!(
            store.set_at(
                SettingKey::new("m", "voices"),
                Layer::Global,
                &SettingValue::Int {
                    value: 3,
                    range: None,
                },
            ),
            Ok(())
        );
        // Host reports customized value 3 with a widened range (1..10).
        let widened = [Setting::new(
            "voices",
            "Voices",
            SettingValue::Int {
                value: 3,
                range: Some((1, 10)),
            },
        )
        .ceiling(ScopeLevel(1))];
        assert_eq!(
            store.sync_module(ModuleSpec {
                id: "m",
                category: None,
                display_name: "M",
                rows: &widened,
            }),
            Ok(true)
        );
        store.reset_at(SettingKey::new("m", "voices"), Layer::Global);
        assert_eq!(
            store.get_i32(SettingKey::new("m", "voices"), Lookup::GLOBAL),
            Some(4)
        );

        // Rejected in-scope override is preserved in carried across save/reload and cleared on write.
        let doc = json!({
            "version": 2,
            "settings": {},
            "overrides": { "ext": { "mod": { "voices": 99 } } }
        });
        assert!(store.apply_loaded("m", &doc));
        store.mark_dirty("m");
        let writes = store.take_dirty_writes();
        match &writes[0] {
            ModuleWrite::Write { json, .. } => assert!(json.contains("\"voices\": 99")),
            ModuleWrite::Remove { .. } => panic!("expected rejected override to be carried"),
        }
        assert_eq!(
            store.set_at(
                SettingKey::new("m", "voices"),
                Layer::override_at("ext", "mod"),
                &SettingValue::Int {
                    value: 6,
                    range: None,
                },
            ),
            Ok(())
        );
        let writes = store.take_dirty_writes();
        match &writes[0] {
            ModuleWrite::Write { json, .. } => {
                assert!(json.contains("\"voices\": 6"));
                assert!(!json.contains("\"voices\": 99"));
            }
            ModuleWrite::Remove { .. } => panic!("expected updated override write"),
        }
    }
}
