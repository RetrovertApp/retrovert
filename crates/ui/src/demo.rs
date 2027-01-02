use crate::model::{RepeatMode, ThemeKind, UiCommand, UiSnapshot};

pub struct DemoSession {
    snapshot: UiSnapshot,
}

impl Default for DemoSession {
    fn default() -> Self {
        Self::new()
    }
}

impl DemoSession {
    #[must_use]
    pub fn new() -> Self {
        let snapshot = UiSnapshot {
            tracks: Vec::new(),
            current_track: 0,
            is_playing: false,
            elapsed_sec: 0.0,
            order: 0,
            pattern: 0,
            row: 0,
            subsong: 1,
            shuffle: false,
            repeat: RepeatMode::All,
            favorite: false,
            volume: 0.78,
            muted: false,
            theme: ThemeKind::Modern,
            voices: Vec::new(),
            waveform_bars: Vec::new(),
            status_message: None,
        };
        Self { snapshot }
    }

    #[must_use]
    pub fn snapshot(&self) -> &UiSnapshot {
        &self.snapshot
    }

    pub fn set_status_message(&mut self, msg: Option<String>) {
        self.snapshot.status_message = msg;
    }

    pub fn apply(&mut self, cmd: UiCommand) {
        match cmd {
            UiCommand::ToggleShuffle => {
                self.snapshot.shuffle = !self.snapshot.shuffle;
            }
            UiCommand::CycleRepeat => {
                self.snapshot.repeat = self.snapshot.repeat.next();
            }
            UiCommand::ToggleFavorite => {
                self.snapshot.favorite = !self.snapshot.favorite;
            }
            UiCommand::SetVolume(vol) => {
                self.snapshot.volume = vol.clamp(0.0, 1.0);
                if self.snapshot.volume > 0.0 {
                    self.snapshot.muted = false;
                }
            }
            UiCommand::ToggleMute => {
                self.snapshot.muted = !self.snapshot.muted;
            }
            UiCommand::TogglePlayPause
            | UiCommand::Stop
            | UiCommand::PrevTrack
            | UiCommand::NextTrack
            | UiCommand::SelectTrack(_)
            | UiCommand::SeekRatio(_)
            | UiCommand::StepSubsong(_)
            | UiCommand::OpenFile
            | UiCommand::CheckPluginUpdates
            | UiCommand::ToggleSettings
            | UiCommand::SelectTab(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_session_ignores_playback_navigation_and_seek_commands() {
        let mut session = DemoSession::new();
        for cmd in [
            UiCommand::TogglePlayPause,
            UiCommand::Stop,
            UiCommand::PrevTrack,
            UiCommand::NextTrack,
            UiCommand::SelectTrack(0),
            UiCommand::SeekRatio(0.5),
            UiCommand::StepSubsong(1),
        ] {
            session.apply(cmd);
        }

        let snap = session.snapshot();
        assert!(snap.tracks.is_empty());
        assert!(snap.active_track().is_none());
        assert!(snap.voices.is_empty());
        assert_eq!(snap.waveform_bars, Vec::<f32>::new());
        assert!(!snap.is_playing);
        assert!(snap.elapsed_sec.abs() < f32::EPSILON);
        assert_eq!(snap.subsong, 1);
    }
}
