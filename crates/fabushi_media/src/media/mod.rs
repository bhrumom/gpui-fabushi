//! Auto-generated module tree

pub mod capture;
pub use capture::*;
pub mod audio;
pub use audio::*;
pub mod player;
pub use player::*;
pub mod streaming;
pub use streaming::*;
pub mod view;
pub use view::*;
pub mod video_decoder;
pub use video_decoder::{
    build_minimal_mp4_container, probe_mp4_header_pure_rust, DecodedVideoFrame, RecordedVideoNote,
    RoundVideoNoteRecorder, VideoDecodeBackend, VideoFramePlayer, VideoMetadata,
    ROUND_VIDEO_DIAMETER,
};
