//! Shared headless audio and plugin-catalog host runtime for Retrovert.
//!
//! Owns the canonical dev update-channel configuration, the lock-free SPSC
//! audio ring buffer feeding `cpal`, and the background audio/catalog worker
//! consumed by both `retrovert-player-desktop` and `retrovert-ui`.

pub mod channel;
pub mod output;
pub mod worker;

pub use channel::{
    DEV_ARTIFACTS, DEV_METADATA, DEV_ROOT, default_catalog_root, dev_catalog_config,
    dev_channel_config, discover_plugin_files,
};
pub use output::{
    AudioOutput, AudioRingConsumer, AudioRingProducer, CHANNELS, MAX_FRAMES, SAMPLE_RATE,
    audio_ring, start_cpal_output,
};
pub use worker::{
    AudioRuntime, CatalogSnapshot, InitInfo, MountedTrack, PluginSettingWrite,
    PluginSettingsModule, PluginSource, RuntimeConfig, RuntimeObserver, RuntimeStatus,
};
