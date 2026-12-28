//! Proof-point UI view implemented purely against `retrovert-view-api`, `retrovert-messages`,
//! and `retrovert-ui-service` (zero direct `flowi` or `AudioSession` dependency).

use retrovert_messages::{
    CatalogPhase, CatalogUpdated, CheckCatalogUpdates, PlaybackState, PlaybackStatus, Stop,
    TogglePause,
};
use retrovert_ui_service::{UiBundle, UiContainerConfig, UiFontRole, UiTextConfig};
use retrovert_view_api::{Services, View, ViewSession};

/// Compact transport and catalog strip driven solely through typed messages and UI services.
pub struct TransportPluginView {
    ui: UiBundle,
}

impl TransportPluginView {
    /// Creates a new transport view instance using host-provided UI services.
    #[must_use]
    pub fn create(services: &Services<'_>) -> Option<Self> {
        Some(Self {
            ui: UiBundle::from_services(services)?,
        })
    }
}

impl View for TransportPluginView {
    fn update(&mut self, session: &ViewSession<'_>) {
        let ctx = self.ui.borrow(session);
        let status = session.latest::<PlaybackStatus>();
        let catalog = session.latest::<CatalogUpdated>();

        let is_playing = status
            .as_ref()
            .is_some_and(|s| s.state() == PlaybackState::Playing);
        let state_label = match status
            .as_ref()
            .map(retrovert_messages::PlaybackStatusView::state)
        {
            Some(PlaybackState::Playing) => "PLAYING",
            Some(PlaybackState::Paused) => "PAUSED",
            Some(PlaybackState::Loading) => "LOADING",
            Some(PlaybackState::Finished) => "FINISHED",
            Some(PlaybackState::Error) => "ERROR",
            Some(PlaybackState::Idle) | None => "IDLE",
        };
        let pos_ms = status.as_ref().map_or(0, |s| s.position_ms().max(0));
        let secs = pos_ms / 1_000;
        let timecode = format!("{:02}:{:02}", secs / 60, secs % 60);

        ctx.core.row(
            UiContainerConfig {
                gap: 8.0,
                padding: 8.0,
            },
            || {
                ctx.core.text_styled_with(
                    state_label,
                    UiTextConfig {
                        color_rgba: ctx.palette.accent,
                        font_size: 12.0,
                        letter_spacing: 1.0,
                        font_role: UiFontRole::Mono as u32,
                        elide: false,
                    },
                );
                ctx.core
                    .text_mono_colored(&timecode, ctx.palette.text_primary);

                if ctx
                    .core
                    .button_toggle_named(
                        "transport_play_pause",
                        if is_playing { "Pause" } else { "Play" },
                        is_playing,
                    )
                    .clicked
                {
                    session.send::<TogglePause>(|b| {
                        TogglePause::write(b);
                    });
                }

                if ctx.core.button_named("transport_stop", "Stop").clicked {
                    session.send::<Stop>(|b| {
                        Stop::write(b);
                    });
                }

                ctx.core.flex_spacer();

                if let Some(cat) = catalog {
                    let label = match cat.phase() {
                        CatalogPhase::Checking => "Checking updates...",
                        CatalogPhase::Applying => "Updating plugins...",
                        CatalogPhase::Idle => "Check Updates",
                    };
                    if ctx.core.button_named("catalog_check", label).clicked {
                        session.send::<CheckCatalogUpdates>(|b| {
                            CheckCatalogUpdates::write(b);
                        });
                    }
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::HostServices;

    #[test]
    #[allow(unsafe_code)]
    fn transport_plugin_view_acquires_all_ui_services() {
        let host = HostServices::new();
        let view = host.with_get_service(|get_service, ptr| {
            // SAFETY: `get_service` and `ptr` stay valid until `host` is dropped.
            let services = unsafe { Services::new(Some(get_service), ptr) };
            TransportPluginView::create(&services)
        });
        assert!(view.is_some());
    }
}
