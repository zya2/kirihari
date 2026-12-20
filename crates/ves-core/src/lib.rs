//! ves-core: the GUI-independent heart of Kirihari（きりはり）.
//!
//! - [`model`]: project/track/clip/media data shapes (Phase 2:
//!   keyframes, text clips, transitions, effects, speed, fades,
//!   markers).
//! - [`editor`]: undoable editing commands (split, trim, move, ripple…).
//! - [`eval`]: pure timeline evaluation shared by preview and export.
//! - [`io`]: `.kirihari` JSON save/load (legacy `.vesproj` readable)
//!   and autosave recovery.

pub mod editor;
pub mod eval;
pub mod io;
pub mod model;
pub mod subtitle;

pub use editor::{EditError, Editor, NewClip};
pub use eval::{evaluate, top_video_clip_at, visible_video_clips_at, ClipEval, TrackEval};
pub use model::{
    apply_motion_track, apply_motion_track_with_options, eval_keyframes, split_keyframes,
    text_presets, two_point_transform, ChromaKey, Clip, ClipId, ClipKind, Crop, Effects, Interp,
    Keyframe, KeyframeProp, Keyframes, Marker, Media, MediaId, MediaKind, MotionTrack,
    OutlineLayer, Project, TextAlign, TextAnimKind, TextAnimation, TextProps, Track, TrackId,
    TrackKind, TrackingApplyOptions, TrackingApplyReport, TrackingSample, Transform, Transition,
    TransitionId, TransitionKind, EPS, FPS_PRESETS, MAX_SPEED, MAX_TRACK_VOLUME, MIN_SPEED,
    RESOLUTION_PRESETS, TRACKING_DEFAULT_POSITION_TOLERANCE_PX,
    TRACKING_DEFAULT_ROTATION_TOLERANCE_DEG, TRACKING_DEFAULT_SCALE_TOLERANCE,
    TRACKING_MAX_KEYFRAMES_PER_PROPERTY,
};
pub use subtitle::{
    default_subtitle_style, normalize_segments, parse_srt, segments_to_srt, split_long_segments,
    track_to_srt, SubtitleSegment, DEFAULT_MAX_SUBTITLE_CHARS, MIN_SUBTITLE_DURATION,
};
