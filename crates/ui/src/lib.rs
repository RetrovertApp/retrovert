//! Flowi-based desktop UI for Retrovert.

/// Top-level UI state machine and command router.
pub mod app;
mod demo;
mod file_dialog;
/// Startup font discovery and loading.
pub mod font;
mod model;
/// Background audio and plugin-catalog session adapter.
pub mod player_session;
/// Headless PNG screenshot capture.
pub mod screenshot;
/// Host-side `flowi` adapters for `retrovert-ui-service`.
#[allow(unsafe_code)]
pub mod services;
/// Message-passing session bridge connecting UI views to [`player_session::AudioSession`].
#[allow(unsafe_code)]
pub mod session;
mod theme;
mod views;
