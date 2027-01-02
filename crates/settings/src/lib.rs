//! Declarative, module-namespaced settings store with configurable override
//! scopes and v2 delta-only JSON persistence.
//!
//! Designed to be UI-framework agnostic so multiple hosts (Retrovert,
//! `replay_frontend`, etc.) can share the same schema model, validation,
//! scoped override resolution, change tracking, and persistence format.

pub mod store;
pub mod types;

pub use store::SettingsStore;
pub use types::{
    Layer, Lookup, ModuleSpec, ModuleView, ModuleWrite, ScopeLevel, Setting, SettingKey,
    SettingValue, SettingsError,
};
