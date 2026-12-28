//! Core typed message definitions for Retrovert (`rv.pdm`).

#[allow(
    missing_docs,
    unsafe_code,
    clippy::all,
    clippy::pedantic,
    clippy::undocumented_unsafe_blocks,
    clippy::unwrap_used,
    clippy::expect_used
)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/rv.rs"));
}

pub use generated::*;

/// Raw `.pdm` schema source text exchanged across plugin boundaries.
pub const SCHEMA: &str = include_str!("../rv.pdm");

#[cfg(test)]
mod tests {
    use super::*;
    use msg::{Builder, Message, view};

    #[test]
    fn open_track_and_playback_status_roundtrip() {
        let mut builder = Builder::new();
        OpenTrack::write(&mut builder)
            .req_id(42)
            .path("/music/test.mod")
            .subsong(1);
        let decoded = view::<OpenTrack>(builder.as_bytes());
        assert!(decoded.is_ok(), "{decoded:?}");
        if let Ok(cmd) = decoded {
            assert_eq!(cmd.req_id(), 42);
            assert_eq!(cmd.path(), "/music/test.mod");
            assert_eq!(cmd.subsong(), 1);
        }

        let mut builder = Builder::new();
        PlaybackStatus::write(&mut builder)
            .state(PlaybackState::Playing)
            .position_ms(12_345)
            .duration_ms(180_000)
            .subsong(1)
            .subsong_count(3)
            .order(2)
            .pattern(4)
            .row(16)
            .error("");
        let decoded = view::<PlaybackStatus>(builder.as_bytes());
        assert!(decoded.is_ok(), "{decoded:?}");
        if let Ok(ev) = decoded {
            assert_eq!(ev.state(), PlaybackState::Playing);
            assert_eq!(ev.position_ms(), 12_345);
            assert_eq!(ev.row(), 16);
            assert_eq!(ev.error(), "");
        }
    }

    #[test]
    fn viz_frame_roundtrip_and_schema_parses() {
        let parsed = msgc::parse(SCHEMA);
        assert!(parsed.is_ok(), "{parsed:?}");
        if let Ok(schema) = parsed {
            assert_eq!(schema.namespace, "rv");
            assert!(msgc::layout_hash(&schema).is_ok());
        }

        let mut builder = Builder::new();
        let samples = [0.0_f32, 0.5, -0.5, 1.0];
        let mut frame = VizFrame::write(&mut builder);
        frame.position_ms(500).order(1).pattern(2).row(8);
        frame.channels(1, |idx, mut ch| {
            assert_eq!(idx, 0);
            ch.name("CH1").peak(0.75).samples(&samples);
        });
        let decoded = view::<VizFrame>(builder.as_bytes());
        assert!(decoded.is_ok(), "{decoded:?}");
        if let Ok(ev) = decoded {
            assert_eq!(ev.position_ms(), 500);
            assert_eq!(ev.channels().len(), 1);
            if let Some(ch) = ev.channels().get(0) {
                assert_eq!(ch.name(), "CH1");
                assert!((ch.peak() - 0.75).abs() < f32::EPSILON);
                assert_eq!(ch.samples().len(), 4);
                assert_eq!(ch.samples().get(2), Some(-0.5));
            }
        }
        assert_ne!(OpenTrack::message().id, PlaybackStatus::message().id);
    }
}
