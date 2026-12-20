//! Editing operations with undo/redo.
//!
//! Every mutation goes through a [`Command`]. Applying a command returns
//! its inverse, which is what the undo stack stores; this keeps undo
//! exact (including ripple deletes that shift many clips) without
//! snapshotting the whole project on every edit.
//!
//! One wrinkle: clip edits can orphan transitions (their cut point
//! disappears). `Editor::execute` therefore snapshots the transition
//! list before each command, prunes orphans afterwards, and wraps the
//! inverse in [`Command::RestoreTransitions`] so undo/redo restore the
//! exact transition list alongside the clips.

use crate::model::*;
use crate::subtitle::{normalize_segments, SubtitleSegment};
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum EditError {
    TrackNotFound(TrackId),
    ClipNotFound(ClipId),
    MediaNotFound(MediaId),
    TransitionNotFound(TransitionId),
    MarkerNotFound,
    /// The operation would make two clips overlap on one track.
    Overlap {
        track: TrackId,
    },
    /// The track is locked.
    LockedTrack(TrackId),
    /// A track that still holds clips cannot be removed.
    TrackNotEmpty(TrackId),
    /// A numeric range (in/out/duration/start) is invalid.
    InvalidRange(String),
    /// Split point is not strictly inside the clip.
    SplitOutsideClip,
    /// Media kind does not fit the track kind (e.g. audio-only media on
    /// a video track, or a text clip on an audio track).
    KindMismatch,
}

impl fmt::Display for EditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EditError::TrackNotFound(_) => write!(f, "トラックが見つかりません"),
            EditError::ClipNotFound(_) => write!(f, "クリップが見つかりません"),
            EditError::MediaNotFound(_) => write!(f, "素材が見つかりません"),
            EditError::TransitionNotFound(_) => write!(f, "トランジションが見つかりません"),
            EditError::MarkerNotFound => write!(f, "マーカーが見つかりません"),
            EditError::Overlap { .. } => {
                write!(f, "同じトラックのクリップと重なってしまいます")
            }
            EditError::LockedTrack(_) => write!(f, "トラックがロックされています"),
            EditError::TrackNotEmpty(_) => {
                write!(f, "クリップのあるトラックは削除できません")
            }
            EditError::InvalidRange(msg) => write!(f, "範囲が不正です: {msg}"),
            EditError::SplitOutsideClip => {
                write!(f, "分割位置がクリップの内側ではありません")
            }
            EditError::KindMismatch => {
                write!(f, "素材の種類がトラックに合いません")
            }
        }
    }
}

impl std::error::Error for EditError {}

/// Parameters for placing a new media clip. The clip id is allocated
/// by the editor so that redo can recreate the identical clip.
#[derive(Debug, Clone, PartialEq)]
pub struct NewClip {
    pub media_id: MediaId,
    pub timeline_start: f64,
    pub source_in: f64,
    pub duration: f64,
}

#[derive(Debug, Clone, PartialEq)]
enum Command {
    InsertClip {
        track: TrackId,
        clip: Clip,
    },
    RemoveClip {
        track: TrackId,
        clip_id: ClipId,
    },
    /// Restores a removed clip and the pre-ripple positions of shifted
    /// clips. Only produced as the inverse of a ripple delete.
    RestoreRipple {
        track: TrackId,
        removed: Clip,
        shifted: Vec<(ClipId, f64)>,
    },
    RippleDelete {
        track: TrackId,
        clip_id: ClipId,
    },
    /// Replaces a clip's placement fields (start/in/duration) together
    /// with the keyframes/fades that placement implies. Move, trim and
    /// slip are all expressed through this so their inverses are exact.
    SetPlacement {
        track: TrackId,
        clip_id: ClipId,
        timeline_start: f64,
        source_in: f64,
        duration: f64,
        keyframes: Keyframes,
        audio_fade_in: f64,
        audio_fade_out: f64,
    },
    SetClipProps {
        track: TrackId,
        clip_id: ClipId,
        volume: f64,
        opacity: f64,
    },
    SetTransform {
        track: TrackId,
        clip_id: ClipId,
        transform: Transform,
    },
    SetKeyframes {
        track: TrackId,
        clip_id: ClipId,
        keyframes: Keyframes,
    },
    SetEffects {
        track: TrackId,
        clip_id: ClipId,
        effects: Effects,
    },
    SetSpeed {
        track: TrackId,
        clip_id: ClipId,
        speed: f64,
        duration: f64,
        keyframes: Keyframes,
        audio_fade_in: f64,
        audio_fade_out: f64,
    },
    SetAudioFades {
        track: TrackId,
        clip_id: ClipId,
        audio_fade_in: f64,
        audio_fade_out: f64,
    },
    SetReverse {
        track: TrackId,
        clip_id: ClipId,
        reverse: bool,
    },
    SetFreeze {
        track: TrackId,
        clip_id: ClipId,
        freeze_at: Option<f64>,
    },
    SetTextProps {
        track: TrackId,
        clip_id: ClipId,
        props: TextProps,
    },
    SplitClip {
        track: TrackId,
        clip_id: ClipId,
        at: f64,
        /// Id for the right-hand part, pre-allocated for redo stability.
        new_clip_id: ClipId,
    },
    /// Inverse of a split: removes the right part and restores the
    /// original clip wholesale.
    Unsplit {
        track: TrackId,
        original: Clip,
        created_id: ClipId,
        /// The split point, so redo can split at the same place.
        at: f64,
    },
    SetTrackFlags {
        track: TrackId,
        locked: bool,
        muted: bool,
        hidden: bool,
    },
    SetTrackAudio {
        track: TrackId,
        volume: f64,
        pan: f64,
        muted: bool,
        solo: bool,
    },
    InsertTrack {
        track: Track,
        index: usize,
    },
    RemoveTrack {
        track_id: TrackId,
    },
    /// Removes a track even when it still holds clips. Only produced
    /// as the inverse of inserting a track that already carries clips
    /// (subtitle-track import), so undoing that import works; the
    /// public `remove_track` keeps its empty-track guard.
    RemoveTrackForce {
        track_id: TrackId,
    },
    /// Moves a clip between tracks. `clip` carries the placement the
    /// clip should have after the move; the inverse carries the old one.
    MoveClipToTrack {
        from: TrackId,
        to: TrackId,
        clip: Clip,
    },
    /// Adds a transition, replacing any existing one at the same cut
    /// point on the same track.
    UpsertTransition {
        transition: Transition,
    },
    /// Inserts a transition without adjacency validation. Only used
    /// as the inverse of a transition removal (the surrounding
    /// `RestoreTransitions` snapshot makes it exact regardless).
    InsertTransitionExact {
        transition: Transition,
    },
    RemoveTransition {
        id: TransitionId,
    },
    SetTransition {
        id: TransitionId,
        duration: f64,
        kind: TransitionKind,
    },
    AddMarker {
        marker: Marker,
        index: usize,
    },
    RemoveMarker {
        index: usize,
    },
    SetMarker {
        index: usize,
        marker: Marker,
    },
    SetProjectSettings {
        width: u32,
        height: u32,
        fps: f64,
    },
    /// Inserts an analysed motion track at `index` (the inverse of
    /// a removal restores the exact position in the list).
    InsertMotionTrack {
        track: MotionTrack,
        index: usize,
    },
    RemoveMotionTrack {
        id: u64,
    },
    /// Applies `inner`, then replaces the whole transition list with
    /// `transitions`. Wraps every inverse produced by
    /// `Editor::execute` so that orphan-transition pruning is undone
    /// exactly. Its own inverse captures the transition list as it was
    /// before applying, which makes undo/redo symmetric.
    RestoreTransitions {
        inner: Box<Command>,
        transitions: Vec<Transition>,
    },
}

fn check_track_writable(project: &Project, track_id: TrackId) -> Result<&Track, EditError> {
    let track = project
        .track(track_id)
        .ok_or(EditError::TrackNotFound(track_id))?;
    if track.locked {
        return Err(EditError::LockedTrack(track_id));
    }
    Ok(track)
}

fn validate_placement(
    project: &Project,
    track_id: TrackId,
    candidate: &Clip,
    ignore: Option<ClipId>,
) -> Result<(), EditError> {
    let track = check_track_writable(project, track_id)?;
    if candidate.timeline_start < -EPS {
        return Err(EditError::InvalidRange(
            "タイムライン開始位置が負です".into(),
        ));
    }
    if candidate.duration <= EPS {
        return Err(EditError::InvalidRange("クリップの長さが不正です".into()));
    }
    match &candidate.kind {
        ClipKind::Media(media_id) => {
            let media = project
                .media(*media_id)
                .ok_or(EditError::MediaNotFound(*media_id))?;
            match (track.kind, media.kind) {
                (TrackKind::Video, MediaKind::Audio) => return Err(EditError::KindMismatch),
                (TrackKind::Audio, MediaKind::Image) => return Err(EditError::KindMismatch),
                (TrackKind::Audio, MediaKind::Video) if !media.has_audio => {
                    return Err(EditError::KindMismatch)
                }
                _ => {}
            }
            if !(MIN_SPEED - EPS..=MAX_SPEED + EPS).contains(&candidate.speed) {
                return Err(EditError::InvalidRange(format!(
                    "速度は{MIN_SPEED}〜{MAX_SPEED}倍です"
                )));
            }
            // Source range check is speed-aware: the clip covers the
            // integral of its speed curve in source seconds. Freeze
            // clips only need the frozen instant inside the media.
            if let Some(freeze) = candidate.freeze_at {
                if freeze < -EPS || freeze > media.duration + EPS {
                    return Err(EditError::InvalidRange("素材の範囲を超えています".into()));
                }
            } else if !media.range_fits(candidate.source_in, candidate.source_duration()) {
                return Err(EditError::InvalidRange("素材の範囲を超えています".into()));
            }
        }
        ClipKind::Text(_) => {
            if track.kind != TrackKind::Video {
                return Err(EditError::KindMismatch);
            }
            if candidate.source_in.abs() > EPS {
                return Err(EditError::InvalidRange(
                    "テキストクリップのイン点は0です".into(),
                ));
            }
        }
    }
    if track.would_overlap(candidate, ignore) {
        return Err(EditError::Overlap { track: track_id });
    }
    Ok(())
}

/// Validates that a transition of `duration` can sit at `cut_time` on
/// `track_id`: two clips must be adjacent there, and the centred
/// window must fit inside both neighbours (`duration / 2` on each
/// side).
fn validate_transition(
    project: &Project,
    track_id: TrackId,
    cut_time: f64,
    duration: f64,
) -> Result<(), EditError> {
    let track = project
        .track(track_id)
        .ok_or(EditError::TrackNotFound(track_id))?;
    if track.locked {
        return Err(EditError::LockedTrack(track_id));
    }
    let (left, right) = track
        .adjacent_pair_at(cut_time)
        .ok_or_else(|| EditError::InvalidRange("カット点に隣接するクリップがありません".into()))?;
    if duration <= EPS || !duration.is_finite() {
        return Err(EditError::InvalidRange(
            "トランジションの長さが不正です".into(),
        ));
    }
    if duration > 2.0 * left.duration.min(right.duration) + EPS {
        return Err(EditError::InvalidRange(
            "トランジションが隣のクリップより長すぎます".into(),
        ));
    }
    Ok(())
}

/// Removes transitions whose cut point no longer has two adjacent
/// clips (the clip edit that caused this is captured by the
/// surrounding `RestoreTransitions` snapshot, so undo restores them).
fn prune_orphan_transitions(project: &mut Project) {
    let tracks = &project.tracks;
    project.transitions.retain(|tr| {
        tracks
            .iter()
            .find(|t| t.id == tr.track_id)
            .map(|t| t.adjacent_pair_at(tr.cut_time).is_some())
            .unwrap_or(false)
    });
}

fn clamp_fades(duration: f64, fade_in: f64, fade_out: f64) -> (f64, f64) {
    let max = (duration / 2.0).max(0.0);
    (fade_in.clamp(0.0, max), fade_out.clamp(0.0, max))
}

impl Command {
    /// Applies the command and returns its inverse.
    fn apply(self, project: &mut Project) -> Result<Command, EditError> {
        match self {
            Command::InsertClip { track, clip } => {
                validate_placement(project, track, &clip, None)?;
                let clip_id = clip.id;
                let t = project.track_mut(track).unwrap();
                t.clips.push(clip);
                t.sort_clips();
                Ok(Command::RemoveClip { track, clip_id })
            }
            Command::RemoveClip { track, clip_id } => {
                check_track_writable(project, track)?;
                let t = project.track_mut(track).unwrap();
                let index = t
                    .clip_index(clip_id)
                    .ok_or(EditError::ClipNotFound(clip_id))?;
                let removed = t.clips.remove(index);
                Ok(Command::InsertClip {
                    track,
                    clip: removed,
                })
            }
            Command::RippleDelete { track, clip_id } => {
                check_track_writable(project, track)?;
                let (removed, shifted) = {
                    let t = project.track_mut(track).unwrap();
                    let index = t
                        .clip_index(clip_id)
                        .ok_or(EditError::ClipNotFound(clip_id))?;
                    let removed = t.clips.remove(index);
                    let gap = removed.duration;
                    let mut shifted = Vec::new();
                    for clip in t.clips.iter_mut() {
                        if clip.timeline_start >= removed.timeline_end() - EPS {
                            shifted.push((clip.id, clip.timeline_start));
                            clip.timeline_start -= gap;
                        }
                    }
                    t.sort_clips();
                    (removed, shifted)
                };
                // Cuts between two surviving shifted clips move with
                // them; cuts touching the removed clip are pruned by
                // `execute` (and restored on undo via the snapshot).
                let gap = removed.duration;
                for tr in project.transitions.iter_mut() {
                    if tr.track_id == track && tr.cut_time > removed.timeline_end() + EPS {
                        tr.cut_time -= gap;
                    }
                }
                Ok(Command::RestoreRipple {
                    track,
                    removed,
                    shifted,
                })
            }
            Command::RestoreRipple {
                track,
                removed,
                shifted,
            } => {
                let t = project
                    .track_mut(track)
                    .ok_or(EditError::TrackNotFound(track))?;
                for (id, start) in &shifted {
                    if let Some(clip) = t.clip_mut(*id) {
                        clip.timeline_start = *start;
                    }
                }
                let removed_id = removed.id;
                t.clips.push(removed);
                t.sort_clips();
                Ok(Command::RippleDelete {
                    track,
                    clip_id: removed_id,
                })
            }
            Command::SetPlacement {
                track,
                clip_id,
                timeline_start,
                source_in,
                duration,
                keyframes,
                audio_fade_in,
                audio_fade_out,
            } => {
                let old = {
                    let t = check_track_writable(project, track)?;
                    let clip = t.clip(clip_id).ok_or(EditError::ClipNotFound(clip_id))?;
                    let mut candidate = clip.clone();
                    candidate.timeline_start = timeline_start;
                    candidate.source_in = source_in;
                    candidate.duration = duration;
                    candidate.keyframes = keyframes.clone();
                    validate_placement(project, track, &candidate, Some(clip_id))?;
                    (
                        clip.timeline_start,
                        clip.source_in,
                        clip.duration,
                        clip.keyframes.clone(),
                        clip.audio_fade_in,
                        clip.audio_fade_out,
                    )
                };
                let t = project.track_mut(track).unwrap();
                let clip = t.clip_mut(clip_id).unwrap();
                clip.timeline_start = timeline_start;
                clip.source_in = source_in;
                clip.duration = duration;
                clip.keyframes = keyframes;
                clip.audio_fade_in = audio_fade_in;
                clip.audio_fade_out = audio_fade_out;
                t.sort_clips();
                Ok(Command::SetPlacement {
                    track,
                    clip_id,
                    timeline_start: old.0,
                    source_in: old.1,
                    duration: old.2,
                    keyframes: old.3,
                    audio_fade_in: old.4,
                    audio_fade_out: old.5,
                })
            }
            Command::SetClipProps {
                track,
                clip_id,
                volume,
                opacity,
            } => {
                if volume < 0.0 || !(0.0..=1.0).contains(&opacity) {
                    return Err(EditError::InvalidRange(
                        "音量は0以上、不透明度は0〜1です".into(),
                    ));
                }
                check_track_writable(project, track)?;
                let t = project.track_mut(track).unwrap();
                let clip = t
                    .clip_mut(clip_id)
                    .ok_or(EditError::ClipNotFound(clip_id))?;
                let old = (clip.volume, clip.transform.opacity);
                clip.volume = volume;
                clip.transform.opacity = opacity;
                Ok(Command::SetClipProps {
                    track,
                    clip_id,
                    volume: old.0,
                    opacity: old.1,
                })
            }
            Command::SetTransform {
                track,
                clip_id,
                transform,
            } => {
                check_track_writable(project, track)?;
                let t = project.track_mut(track).unwrap();
                let clip = t
                    .clip_mut(clip_id)
                    .ok_or(EditError::ClipNotFound(clip_id))?;
                let old = clip.transform;
                clip.transform = transform;
                Ok(Command::SetTransform {
                    track,
                    clip_id,
                    transform: old,
                })
            }
            Command::SetKeyframes {
                track,
                clip_id,
                keyframes,
            } => {
                check_track_writable(project, track)?;
                let t = project.track_mut(track).unwrap();
                let clip = t
                    .clip_mut(clip_id)
                    .ok_or(EditError::ClipNotFound(clip_id))?;
                let old = std::mem::replace(&mut clip.keyframes, keyframes);
                Ok(Command::SetKeyframes {
                    track,
                    clip_id,
                    keyframes: old,
                })
            }
            Command::SetEffects {
                track,
                clip_id,
                effects,
            } => {
                check_track_writable(project, track)?;
                let t = project.track_mut(track).unwrap();
                let clip = t
                    .clip_mut(clip_id)
                    .ok_or(EditError::ClipNotFound(clip_id))?;
                let old = clip.effects.clone();
                clip.effects = effects.clamped();
                Ok(Command::SetEffects {
                    track,
                    clip_id,
                    effects: old,
                })
            }
            Command::SetSpeed {
                track,
                clip_id,
                speed,
                duration,
                keyframes,
                audio_fade_in,
                audio_fade_out,
            } => {
                let old = {
                    let t = check_track_writable(project, track)?;
                    let clip = t.clip(clip_id).ok_or(EditError::ClipNotFound(clip_id))?;
                    let mut candidate = clip.clone();
                    candidate.speed = speed;
                    candidate.duration = duration;
                    candidate.keyframes = keyframes.clone();
                    validate_placement(project, track, &candidate, Some(clip_id))?;
                    (
                        clip.speed,
                        clip.duration,
                        clip.keyframes.clone(),
                        clip.audio_fade_in,
                        clip.audio_fade_out,
                    )
                };
                let t = project.track_mut(track).unwrap();
                let clip = t.clip_mut(clip_id).unwrap();
                clip.speed = speed;
                clip.duration = duration;
                clip.keyframes = keyframes;
                clip.audio_fade_in = audio_fade_in;
                clip.audio_fade_out = audio_fade_out;
                t.sort_clips();
                Ok(Command::SetSpeed {
                    track,
                    clip_id,
                    speed: old.0,
                    duration: old.1,
                    keyframes: old.2,
                    audio_fade_in: old.3,
                    audio_fade_out: old.4,
                })
            }
            Command::SetAudioFades {
                track,
                clip_id,
                audio_fade_in,
                audio_fade_out,
            } => {
                check_track_writable(project, track)?;
                let t = project.track_mut(track).unwrap();
                let clip = t
                    .clip_mut(clip_id)
                    .ok_or(EditError::ClipNotFound(clip_id))?;
                let old = (clip.audio_fade_in, clip.audio_fade_out);
                let (fi, fo) = clamp_fades(clip.duration, audio_fade_in, audio_fade_out);
                clip.audio_fade_in = fi;
                clip.audio_fade_out = fo;
                Ok(Command::SetAudioFades {
                    track,
                    clip_id,
                    audio_fade_in: old.0,
                    audio_fade_out: old.1,
                })
            }
            Command::SetReverse {
                track,
                clip_id,
                reverse,
            } => {
                check_track_writable(project, track)?;
                let t = project.track_mut(track).unwrap();
                let clip = t
                    .clip_mut(clip_id)
                    .ok_or(EditError::ClipNotFound(clip_id))?;
                if clip.is_text() {
                    return Err(EditError::InvalidRange(
                        "テキストクリップは逆再生できません".into(),
                    ));
                }
                let old = clip.reverse;
                clip.reverse = reverse;
                Ok(Command::SetReverse {
                    track,
                    clip_id,
                    reverse: old,
                })
            }
            Command::SetFreeze {
                track,
                clip_id,
                freeze_at,
            } => {
                let old = {
                    let t = check_track_writable(project, track)?;
                    let clip = t.clip(clip_id).ok_or(EditError::ClipNotFound(clip_id))?;
                    if clip.is_text() {
                        return Err(EditError::InvalidRange(
                            "テキストクリップはフリーズできません".into(),
                        ));
                    }
                    let mut candidate = clip.clone();
                    candidate.freeze_at = freeze_at;
                    validate_placement(project, track, &candidate, Some(clip_id))?;
                    clip.freeze_at
                };
                let t = project.track_mut(track).unwrap();
                let clip = t.clip_mut(clip_id).unwrap();
                clip.freeze_at = freeze_at;
                Ok(Command::SetFreeze {
                    track,
                    clip_id,
                    freeze_at: old,
                })
            }
            Command::SetTextProps {
                track,
                clip_id,
                props,
            } => {
                check_track_writable(project, track)?;
                let t = project.track_mut(track).unwrap();
                let clip = t
                    .clip_mut(clip_id)
                    .ok_or(EditError::ClipNotFound(clip_id))?;
                match &mut clip.kind {
                    ClipKind::Text(current) => {
                        let old = std::mem::replace(current, props);
                        Ok(Command::SetTextProps {
                            track,
                            clip_id,
                            props: old,
                        })
                    }
                    ClipKind::Media(_) => Err(EditError::InvalidRange(
                        "テキストクリップではありません".into(),
                    )),
                }
            }
            Command::SplitClip {
                track,
                clip_id,
                at,
                new_clip_id,
            } => {
                let original = {
                    let t = check_track_writable(project, track)?;
                    let clip = t.clip(clip_id).ok_or(EditError::ClipNotFound(clip_id))?;
                    if at <= clip.timeline_start + EPS || at >= clip.timeline_end() - EPS {
                        return Err(EditError::SplitOutsideClip);
                    }
                    clip.clone()
                };
                let split_rel = at - original.timeline_start;
                let (left_kfs, right_kfs) = original.keyframes.split_at(
                    split_rel,
                    &original.transform,
                    original.volume,
                    original.speed,
                );
                let mut right = original.clone();
                right.id = new_clip_id;
                right.timeline_start = at;
                // Speed-aware source mapping; text clips keep
                // `source_in = 0`. A reversed clip plays its span
                // backwards, so the left half owns the *end* of the
                // source span and the right half keeps the original
                // in-point (both halves stay reversed). Freeze clips
                // keep their frozen instant on both sides.
                let left_source_in = if original.is_text() || original.freeze_at.is_some() {
                    original.source_in
                } else if original.reverse {
                    original.source_out() - original.source_offset_at_rel(split_rel)
                } else {
                    original.source_in
                };
                right.source_in = if original.is_text() || original.freeze_at.is_some() {
                    original.source_in
                } else if original.reverse {
                    original.source_in
                } else {
                    original.source_in + original.source_offset_at_rel(split_rel)
                };
                right.duration = original.timeline_end() - at;
                right.keyframes = right_kfs;
                // The right half starts mid-content: no fade-in. It
                // keeps the original fade-out (clamped to its length).
                right.audio_fade_in = 0.0;
                right.audio_fade_out = clamp_fades(right.duration, 0.0, original.audio_fade_out).1;
                let t = project.track_mut(track).unwrap();
                let left = t.clip_mut(clip_id).unwrap();
                left.source_in = left_source_in;
                left.duration = split_rel;
                left.keyframes = left_kfs;
                // The left half now ends at the cut: no fade-out. It
                // keeps the original fade-in (clamped).
                left.audio_fade_out = 0.0;
                left.audio_fade_in = clamp_fades(left.duration, original.audio_fade_in, 0.0).0;
                t.clips.push(right);
                t.sort_clips();
                Ok(Command::Unsplit {
                    track,
                    original,
                    created_id: new_clip_id,
                    at,
                })
            }
            Command::Unsplit {
                track,
                original,
                created_id,
                at,
            } => {
                let t = project
                    .track_mut(track)
                    .ok_or(EditError::TrackNotFound(track))?;
                if let Some(index) = t.clip_index(created_id) {
                    t.clips.remove(index);
                }
                let original_id = original.id;
                if let Some(clip) = t.clip_mut(original_id) {
                    *clip = original;
                }
                t.sort_clips();
                Ok(Command::SplitClip {
                    track,
                    clip_id: original_id,
                    at,
                    new_clip_id: created_id,
                })
            }
            Command::SetTrackFlags {
                track,
                locked,
                muted,
                hidden,
            } => {
                let t = project
                    .track_mut(track)
                    .ok_or(EditError::TrackNotFound(track))?;
                let old = (t.locked, t.muted, t.hidden);
                t.locked = locked;
                t.muted = muted;
                t.hidden = hidden;
                Ok(Command::SetTrackFlags {
                    track,
                    locked: old.0,
                    muted: old.1,
                    hidden: old.2,
                })
            }
            Command::SetTrackAudio {
                track,
                volume,
                pan,
                muted,
                solo,
            } => {
                let t = project
                    .track_mut(track)
                    .ok_or(EditError::TrackNotFound(track))?;
                let old = (t.volume, t.pan, t.muted, t.solo);
                t.volume = volume.clamp(0.0, MAX_TRACK_VOLUME);
                t.pan = pan.clamp(-1.0, 1.0);
                t.muted = muted;
                t.solo = solo;
                Ok(Command::SetTrackAudio {
                    track,
                    volume: old.0,
                    pan: old.1,
                    muted: old.2,
                    solo: old.3,
                })
            }
            Command::InsertTrack { track, index } => {
                if project.track(track.id).is_some() {
                    return Err(EditError::InvalidRange("トラックIDが重複しています".into()));
                }
                let track_id = track.id;
                let index = index.min(project.tracks.len());
                project.tracks.insert(index, track);
                Ok(Command::RemoveTrackForce { track_id })
            }
            Command::RemoveTrackForce { track_id } => {
                let index = project
                    .tracks
                    .iter()
                    .position(|t| t.id == track_id)
                    .ok_or(EditError::TrackNotFound(track_id))?;
                let removed = project.tracks.remove(index);
                Ok(Command::InsertTrack {
                    track: removed,
                    index,
                })
            }
            Command::RemoveTrack { track_id } => {
                let index = project
                    .tracks
                    .iter()
                    .position(|t| t.id == track_id)
                    .ok_or(EditError::TrackNotFound(track_id))?;
                let track = &project.tracks[index];
                if track.locked {
                    return Err(EditError::LockedTrack(track_id));
                }
                if !track.clips.is_empty() {
                    return Err(EditError::TrackNotEmpty(track_id));
                }
                let removed = project.tracks.remove(index);
                Ok(Command::InsertTrack {
                    track: removed,
                    index,
                })
            }
            Command::MoveClipToTrack { from, to, clip } => {
                validate_placement(project, to, &clip, None)?;
                check_track_writable(project, from)?;
                let old = {
                    let t = project.track_mut(from).unwrap();
                    let index = t
                        .clip_index(clip.id)
                        .ok_or(EditError::ClipNotFound(clip.id))?;
                    t.clips.remove(index)
                };
                let t = project.track_mut(to).unwrap();
                t.clips.push(clip);
                t.sort_clips();
                Ok(Command::MoveClipToTrack {
                    from: to,
                    to: from,
                    clip: old,
                })
            }
            Command::UpsertTransition { transition } => {
                validate_transition(
                    project,
                    transition.track_id,
                    transition.cut_time,
                    transition.duration,
                )?;
                if let Some(existing) = project.transitions.iter_mut().find(|tr| {
                    tr.track_id == transition.track_id
                        && (tr.cut_time - transition.cut_time).abs() <= EPS
                }) {
                    let old = existing.clone();
                    existing.cut_time = transition.cut_time;
                    existing.duration = transition.duration;
                    existing.kind = transition.kind;
                    Ok(Command::SetTransition {
                        id: old.id,
                        duration: old.duration,
                        kind: old.kind,
                    })
                } else {
                    let id = transition.id;
                    project.transitions.push(transition);
                    Ok(Command::RemoveTransition { id })
                }
            }
            Command::InsertTransitionExact { transition } => {
                let id = transition.id;
                if let Some(existing) = project.transitions.iter_mut().find(|tr| tr.id == id) {
                    *existing = transition;
                } else {
                    project.transitions.push(transition);
                }
                Ok(Command::RemoveTransition { id })
            }
            Command::RemoveTransition { id } => {
                let index = project
                    .transitions
                    .iter()
                    .position(|tr| tr.id == id)
                    .ok_or(EditError::TransitionNotFound(id))?;
                let removed = project.transitions.remove(index);
                Ok(Command::InsertTransitionExact {
                    transition: removed,
                })
            }
            Command::SetTransition { id, duration, kind } => {
                let (track_id, cut_time, old) = {
                    let tr = project
                        .transition(id)
                        .ok_or(EditError::TransitionNotFound(id))?;
                    (tr.track_id, tr.cut_time, (tr.duration, tr.kind))
                };
                validate_transition(project, track_id, cut_time, duration)?;
                let tr = project
                    .transitions
                    .iter_mut()
                    .find(|tr| tr.id == id)
                    .unwrap();
                tr.duration = duration;
                tr.kind = kind;
                Ok(Command::SetTransition {
                    id,
                    duration: old.0,
                    kind: old.1,
                })
            }
            Command::AddMarker { marker, index } => {
                let index = index.min(project.markers.len());
                project.markers.insert(index, marker);
                Ok(Command::RemoveMarker { index })
            }
            Command::RemoveMarker { index } => {
                if index >= project.markers.len() {
                    return Err(EditError::MarkerNotFound);
                }
                let removed = project.markers.remove(index);
                Ok(Command::AddMarker {
                    marker: removed,
                    index,
                })
            }
            Command::SetMarker { index, marker } => {
                if index >= project.markers.len() {
                    return Err(EditError::MarkerNotFound);
                }
                let old = std::mem::replace(&mut project.markers[index], marker);
                Ok(Command::SetMarker { index, marker: old })
            }
            Command::SetProjectSettings { width, height, fps } => {
                if width == 0 || height == 0 || !fps.is_finite() || fps <= 0.0 {
                    return Err(EditError::InvalidRange(
                        "解像度とフレームレートが不正です".into(),
                    ));
                }
                let old = (project.width, project.height, project.fps);
                project.width = width;
                project.height = height;
                project.fps = fps;
                Ok(Command::SetProjectSettings {
                    width: old.0,
                    height: old.1,
                    fps: old.2,
                })
            }
            Command::InsertMotionTrack { track, index } => {
                if project.motion_track(track.id).is_some() {
                    return Err(EditError::InvalidRange(
                        "同じIDのモーショントラックが既にあります".into(),
                    ));
                }
                // The source clip may have been deleted while the
                // analysis ran in the background; storing the track
                // then would leave an orphan nothing can apply.
                if project.find_clip(track.source_clip_id).is_none() {
                    return Err(EditError::ClipNotFound(track.source_clip_id));
                }
                let id = track.id;
                let index = index.min(project.motion_tracks.len());
                project.motion_tracks.insert(index, track);
                Ok(Command::RemoveMotionTrack { id })
            }
            Command::RemoveMotionTrack { id } => {
                let index = project
                    .motion_tracks
                    .iter()
                    .position(|t| t.id == id)
                    .ok_or_else(|| {
                        EditError::InvalidRange("モーショントラックが見つかりません".into())
                    })?;
                let removed = project.motion_tracks.remove(index);
                Ok(Command::InsertMotionTrack {
                    track: removed,
                    index,
                })
            }
            Command::RestoreTransitions { inner, transitions } => {
                let current = project.transitions.clone();
                let inner_inverse = inner.apply(project)?;
                project.transitions = transitions;
                Ok(Command::RestoreTransitions {
                    inner: Box::new(inner_inverse),
                    transitions: current,
                })
            }
        }
    }
}

/// A project plus its undo/redo history. All GUI editing goes through
/// this type so that every change is undoable.
#[derive(Debug, Clone)]
pub struct Editor {
    pub project: Project,
    undo_stack: Vec<Command>,
    redo_stack: Vec<Command>,
    /// Set when the project changed since the last save.
    pub dirty: bool,
}

impl Editor {
    pub fn new(project: Project) -> Self {
        Editor {
            project,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
        }
    }

    fn execute(&mut self, command: Command) -> Result<(), EditError> {
        let transitions_before = self.project.transitions.clone();
        let inverse = command.apply(&mut self.project)?;
        prune_orphan_transitions(&mut self.project);
        self.undo_stack.push(Command::RestoreTransitions {
            inner: Box::new(inverse),
            transitions: transitions_before,
        });
        self.redo_stack.clear();
        self.dirty = true;
        Ok(())
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> Result<bool, EditError> {
        let Some(command) = self.undo_stack.pop() else {
            return Ok(false);
        };
        let inverse = command.apply(&mut self.project)?;
        self.redo_stack.push(inverse);
        self.dirty = true;
        Ok(true)
    }

    pub fn redo(&mut self) -> Result<bool, EditError> {
        let Some(command) = self.redo_stack.pop() else {
            return Ok(false);
        };
        let inverse = command.apply(&mut self.project)?;
        self.undo_stack.push(inverse);
        self.dirty = true;
        Ok(true)
    }

    /// Locates a clip and its track id (for the clip-id-only editing
    /// methods added in Phase 2).
    fn locate(&self, clip_id: ClipId) -> Result<(TrackId, &Clip), EditError> {
        self.project
            .find_clip(clip_id)
            .map(|(track, clip)| (track.id, clip))
            .ok_or(EditError::ClipNotFound(clip_id))
    }

    /// Registers media and returns its id. Media registration is not an
    /// undoable edit (it does not change the timeline).
    pub fn add_media(
        &mut self,
        path: impl Into<String>,
        kind: MediaKind,
        duration: f64,
        width: u32,
        height: u32,
        fps: f64,
        has_audio: bool,
    ) -> MediaId {
        let id = MediaId(self.project.alloc_id());
        self.project.media.push(Media {
            id,
            path: path.into(),
            kind,
            duration,
            width,
            height,
            fps,
            has_audio,
            proxy_path: None,
        });
        self.dirty = true;
        id
    }

    /// Records (or clears) the generated proxy file for a media item.
    /// Like media registration this is not an undoable edit.
    pub fn set_media_proxy(
        &mut self,
        media_id: MediaId,
        proxy_path: Option<String>,
    ) -> Result<(), EditError> {
        let media = self
            .project
            .media
            .iter_mut()
            .find(|m| m.id == media_id)
            .ok_or(EditError::MediaNotFound(media_id))?;
        media.proxy_path = proxy_path;
        self.dirty = true;
        Ok(())
    }

    // ---------- tracks ----------

    /// Adds a track of `kind` with an automatic `V{n}` / `A{n}` name.
    /// Video tracks are inserted right after the existing video
    /// tracks (so the new track composites on top); audio tracks are
    /// appended. Returns the new track id.
    pub fn add_track(&mut self, kind: TrackKind) -> Result<TrackId, EditError> {
        let name = self.project.suggested_track_name(kind);
        let index = match kind {
            TrackKind::Video => self
                .project
                .tracks
                .iter()
                .rposition(|t| t.kind == TrackKind::Video)
                .map(|i| i + 1)
                .unwrap_or(0),
            TrackKind::Audio => self.project.tracks.len(),
        };
        let track = Track {
            id: TrackId(self.project.alloc_id()),
            kind,
            name,
            clips: Vec::new(),
            locked: false,
            muted: false,
            hidden: false,
            volume: 1.0,
            pan: 0.0,
            solo: false,
        };
        let id = track.id;
        self.execute(Command::InsertTrack { track, index })?;
        Ok(id)
    }

    /// Removes a track. Tracks that still hold clips (or are locked)
    /// are rejected.
    pub fn remove_track(&mut self, track_id: TrackId) -> Result<(), EditError> {
        self.execute(Command::RemoveTrack { track_id })
    }

    /// Creates a new video track (on top of the existing video
    /// tracks) holding one text clip per subtitle segment, all
    /// sharing `template` style and `transform` placement. Segments
    /// are normalised first (sorted, overlaps resolved, minimum
    /// duration enforced — see [`normalize_segments`]); split long
    /// cues beforehand with `split_long_segments` if wanted. The
    /// whole import is a single undo step. Returns the new track id
    /// and the number of clips placed.
    pub fn add_subtitle_track(
        &mut self,
        name: impl Into<String>,
        segments: &[SubtitleSegment],
        template: &TextProps,
        transform: Transform,
    ) -> Result<(TrackId, usize), EditError> {
        let segments = normalize_segments(segments);
        if segments.is_empty() {
            return Err(EditError::InvalidRange("字幕セグメントがありません".into()));
        }
        let index = self
            .project
            .tracks
            .iter()
            .rposition(|t| t.kind == TrackKind::Video)
            .map(|i| i + 1)
            .unwrap_or(0);
        let track_id = TrackId(self.project.alloc_id());
        let mut clips = Vec::with_capacity(segments.len());
        for seg in &segments {
            let mut props = template.clone();
            props.text = seg.text.clone();
            let mut clip = Clip::new_text(
                ClipId(self.project.alloc_id()),
                seg.start,
                seg.duration(),
                props,
            );
            clip.transform = transform;
            clips.push(clip);
        }
        let count = clips.len();
        let track = Track {
            id: track_id,
            kind: TrackKind::Video,
            name: name.into(),
            clips,
            locked: false,
            muted: false,
            hidden: false,
            volume: 1.0,
            pan: 0.0,
            solo: false,
        };
        self.execute(Command::InsertTrack { track, index })?;
        Ok((track_id, count))
    }

    /// Sets a track's audio parameters. `volume` is clamped to
    /// 0..=[`MAX_TRACK_VOLUME`], `pan` to -1..=1.
    pub fn set_track_audio(
        &mut self,
        track_id: TrackId,
        volume: f64,
        pan: f64,
        muted: bool,
        solo: bool,
    ) -> Result<(), EditError> {
        if !volume.is_finite() || !pan.is_finite() {
            return Err(EditError::InvalidRange("音量とパンが不正です".into()));
        }
        self.execute(Command::SetTrackAudio {
            track: track_id,
            volume,
            pan,
            muted,
            solo,
        })
    }

    pub fn set_track_flags(
        &mut self,
        track: TrackId,
        locked: bool,
        muted: bool,
        hidden: bool,
    ) -> Result<(), EditError> {
        self.execute(Command::SetTrackFlags {
            track,
            locked,
            muted,
            hidden,
        })
    }

    // ---------- clip placement ----------

    /// Places a media clip on a track. Returns the new clip id.
    pub fn add_clip(&mut self, track: TrackId, new: NewClip) -> Result<ClipId, EditError> {
        let clip = Clip::new_media(
            ClipId(self.project.alloc_id()),
            new.media_id,
            new.timeline_start,
            new.source_in,
            new.duration,
        );
        let id = clip.id;
        self.execute(Command::InsertClip { track, clip })?;
        Ok(id)
    }

    /// Appends a clip at the end of a track (used by "add to timeline").
    pub fn append_clip(
        &mut self,
        track: TrackId,
        media_id: MediaId,
        duration: f64,
    ) -> Result<ClipId, EditError> {
        let start = self
            .project
            .track(track)
            .ok_or(EditError::TrackNotFound(track))?
            .end();
        self.add_clip(
            track,
            NewClip {
                media_id,
                timeline_start: start,
                source_in: 0.0,
                duration,
            },
        )
    }

    /// Places a text (telop) clip on a video track. Returns the new
    /// clip id.
    pub fn add_text_clip(
        &mut self,
        track: TrackId,
        start: f64,
        duration: f64,
        props: TextProps,
    ) -> Result<ClipId, EditError> {
        let clip = Clip::new_text(ClipId(self.project.alloc_id()), start, duration, props);
        let id = clip.id;
        self.execute(Command::InsertClip { track, clip })?;
        Ok(id)
    }

    pub fn remove_clip(&mut self, track: TrackId, clip_id: ClipId) -> Result<(), EditError> {
        self.execute(Command::RemoveClip { track, clip_id })
    }

    /// Deletes a clip and pulls later clips on the same track left to
    /// close the gap.
    pub fn ripple_delete(&mut self, track: TrackId, clip_id: ClipId) -> Result<(), EditError> {
        self.execute(Command::RippleDelete { track, clip_id })
    }

    pub fn move_clip(
        &mut self,
        track: TrackId,
        clip_id: ClipId,
        new_start: f64,
    ) -> Result<(), EditError> {
        let clip = self
            .project
            .track(track)
            .ok_or(EditError::TrackNotFound(track))?
            .clip(clip_id)
            .ok_or(EditError::ClipNotFound(clip_id))?;
        let (source_in, duration, keyframes, fi, fo) = (
            clip.source_in,
            clip.duration,
            clip.keyframes.clone(),
            clip.audio_fade_in,
            clip.audio_fade_out,
        );
        self.execute(Command::SetPlacement {
            track,
            clip_id,
            timeline_start: new_start,
            source_in,
            duration,
            keyframes,
            audio_fade_in: fi,
            audio_fade_out: fo,
        })
    }

    /// Moves a clip to a different track at `new_start`.
    pub fn move_clip_to_track(
        &mut self,
        from: TrackId,
        to: TrackId,
        clip_id: ClipId,
        new_start: f64,
    ) -> Result<(), EditError> {
        if from == to {
            return self.move_clip(from, clip_id, new_start);
        }
        let mut clip = self
            .project
            .track(from)
            .ok_or(EditError::TrackNotFound(from))?
            .clip(clip_id)
            .ok_or(EditError::ClipNotFound(clip_id))?
            .clone();
        clip.timeline_start = new_start;
        self.execute(Command::MoveClipToTrack { from, to, clip })
    }

    /// Trims the head: the clip's timeline start moves to `new_start`
    /// and the source in-point moves by `delta * speed`, so the
    /// content stays aligned with the timeline. Keyframes shift with
    /// the content; the fade-in is shortened by the trimmed amount.
    pub fn trim_head(
        &mut self,
        track: TrackId,
        clip_id: ClipId,
        new_start: f64,
    ) -> Result<(), EditError> {
        let clip = self
            .project
            .track(track)
            .ok_or(EditError::TrackNotFound(track))?
            .clip(clip_id)
            .ok_or(EditError::ClipNotFound(clip_id))?;
        let delta = new_start - clip.timeline_start;
        // Source in-point follows the speed curve integral. Freeze
        // and text clips keep their in-point; a reversed clip's
        // in-point is the *low* end of its span, so trimming the
        // head (which plays from the high end) leaves it unchanged
        // and the span shrinks from the top via the duration.
        let source_in = if clip.is_text() || clip.freeze_at.is_some() || clip.reverse {
            clip.source_in
        } else if delta >= 0.0 {
            clip.source_in + clip.source_offset_at_rel(delta)
        } else {
            clip.source_in + clip.source_offset_extrapolated(delta)
        };
        let duration = clip.duration - delta;
        let keyframes =
            clip.keyframes
                .head_trimmed(delta, &clip.transform, clip.volume, clip.speed);
        let fade_in = if delta > 0.0 {
            (clip.audio_fade_in - delta).max(0.0)
        } else {
            clip.audio_fade_in
        };
        let (fi, fo) = clamp_fades(duration, fade_in, clip.audio_fade_out);
        self.execute(Command::SetPlacement {
            track,
            clip_id,
            timeline_start: new_start,
            source_in,
            duration,
            keyframes,
            audio_fade_in: fi,
            audio_fade_out: fo,
        })
    }

    /// Trims the tail: the clip ends at `new_end` on the timeline.
    /// Keyframes past the new end are dropped (with the end value
    /// baked in); fades are clamped to the new length.
    pub fn trim_tail(
        &mut self,
        track: TrackId,
        clip_id: ClipId,
        new_end: f64,
    ) -> Result<(), EditError> {
        let clip = self
            .project
            .track(track)
            .ok_or(EditError::TrackNotFound(track))?
            .clip(clip_id)
            .ok_or(EditError::ClipNotFound(clip_id))?;
        let start = clip.timeline_start;
        let duration = new_end - start;
        // A reversed clip's tail shows the low end of its source
        // span, so trimming the tail raises the in-point; extending
        // it lowers the in-point (validation catches overruns).
        let source_in = if clip.reverse && clip.freeze_at.is_none() && !clip.is_text() {
            clip.source_out() - clip.source_offset_extrapolated(duration)
        } else {
            clip.source_in
        };
        let keyframes = if duration < clip.duration - EPS {
            clip.keyframes
                .tail_trimmed(duration, &clip.transform, clip.volume, clip.speed)
        } else {
            clip.keyframes.clone()
        };
        let (fi, fo) = clamp_fades(duration, clip.audio_fade_in, clip.audio_fade_out);
        self.execute(Command::SetPlacement {
            track,
            clip_id,
            timeline_start: start,
            source_in,
            duration,
            keyframes,
            audio_fade_in: fi,
            audio_fade_out: fo,
        })
    }

    /// Slip edit: changes the source in-point without moving the
    /// clip. Keyframes stay timeline-relative (they do not follow the
    /// slipped content).
    pub fn set_source_in(
        &mut self,
        track: TrackId,
        clip_id: ClipId,
        source_in: f64,
    ) -> Result<(), EditError> {
        let clip = self
            .project
            .track(track)
            .ok_or(EditError::TrackNotFound(track))?
            .clip(clip_id)
            .ok_or(EditError::ClipNotFound(clip_id))?;
        let (start, duration, keyframes, fi, fo) = (
            clip.timeline_start,
            clip.duration,
            clip.keyframes.clone(),
            clip.audio_fade_in,
            clip.audio_fade_out,
        );
        self.execute(Command::SetPlacement {
            track,
            clip_id,
            timeline_start: start,
            source_in,
            duration,
            keyframes,
            audio_fade_in: fi,
            audio_fade_out: fo,
        })
    }

    /// Splits a clip at timeline time `at`. Returns the id of the new
    /// right-hand clip. The right half's source in-point is
    /// `source_in + (at - start) * speed`; keyframes are split with
    /// the evaluated value baked in at the cut (see
    /// [`Keyframes::split_at`]).
    pub fn split_clip(
        &mut self,
        track: TrackId,
        clip_id: ClipId,
        at: f64,
    ) -> Result<ClipId, EditError> {
        let new_clip_id = ClipId(self.project.alloc_id());
        self.execute(Command::SplitClip {
            track,
            clip_id,
            at,
            new_clip_id,
        })?;
        Ok(new_clip_id)
    }

    /// Splits every clip that strictly contains `at` (all tracks).
    /// Returns how many clips were split.
    pub fn split_all_at(&mut self, at: f64) -> Result<usize, EditError> {
        let targets: Vec<(TrackId, ClipId)> = self
            .project
            .tracks
            .iter()
            .filter(|t| !t.locked)
            .filter_map(|t| {
                t.clip_at(at)
                    .filter(|c| at > c.timeline_start + EPS)
                    .map(|c| (t.id, c.id))
            })
            .collect();
        let count = targets.len();
        for (track, clip) in targets {
            self.split_clip(track, clip, at)?;
        }
        Ok(count)
    }

    // ---------- clip properties ----------

    pub fn set_clip_props(
        &mut self,
        track: TrackId,
        clip_id: ClipId,
        volume: f64,
        opacity: f64,
    ) -> Result<(), EditError> {
        self.execute(Command::SetClipProps {
            track,
            clip_id,
            volume,
            opacity,
        })
    }

    /// Sets a clip's static volume (keyframed volume still overrides
    /// it where keyframes exist).
    pub fn set_clip_volume(&mut self, clip_id: ClipId, volume: f64) -> Result<(), EditError> {
        let (track, clip) = self.locate(clip_id)?;
        let opacity = clip.transform.opacity;
        self.execute(Command::SetClipProps {
            track,
            clip_id,
            volume,
            opacity,
        })
    }

    /// Sets a clip's static transform. `opacity` is clamped to
    /// 0..=1 and `scale` to >= 0; non-finite values are rejected.
    pub fn set_transform(
        &mut self,
        clip_id: ClipId,
        mut transform: Transform,
    ) -> Result<(), EditError> {
        let finite = transform.x.is_finite()
            && transform.y.is_finite()
            && transform.scale.is_finite()
            && transform.rotation_deg.is_finite()
            && transform.opacity.is_finite();
        if !finite {
            return Err(EditError::InvalidRange("トランスフォームが不正です".into()));
        }
        transform.opacity = transform.opacity.clamp(0.0, 1.0);
        transform.scale = transform.scale.max(0.0);
        let (track, _) = self.locate(clip_id)?;
        self.execute(Command::SetTransform {
            track,
            clip_id,
            transform,
        })
    }

    /// Adds or replaces a keyframe at clip-relative time `t_rel`
    /// (must lie within the clip). Values are clamped per property:
    /// opacity to 0..=1, volume and scale to >= 0.
    pub fn set_keyframe(
        &mut self,
        clip_id: ClipId,
        prop: KeyframeProp,
        t_rel: f64,
        v: f64,
        interp: Interp,
    ) -> Result<(), EditError> {
        let (track, clip) = self.locate(clip_id)?;
        if !t_rel.is_finite() || !v.is_finite() {
            return Err(EditError::InvalidRange("キーフレームが不正です".into()));
        }
        if t_rel < -EPS || t_rel > clip.duration + EPS {
            return Err(EditError::InvalidRange(
                "キーフレーム位置がクリップの外です".into(),
            ));
        }
        let t = t_rel.clamp(0.0, clip.duration);
        let v = match prop {
            KeyframeProp::Opacity => v.clamp(0.0, 1.0),
            KeyframeProp::Volume | KeyframeProp::Scale => v.max(0.0),
            KeyframeProp::Speed => v.clamp(MIN_SPEED, MAX_SPEED),
            _ => v,
        };
        let mut keyframes = clip.keyframes.clone();
        keyframes.set(prop, t, v, interp);
        self.execute(Command::SetKeyframes {
            track,
            clip_id,
            keyframes,
        })
    }

    /// Replaces a clip's whole keyframe set in one undo step (UI
    /// quick actions such as opacity fades, which set two
    /// keyframes at once).
    pub fn set_clip_keyframes(
        &mut self,
        clip_id: ClipId,
        keyframes: Keyframes,
    ) -> Result<(), EditError> {
        let (track, _) = self.locate(clip_id)?;
        self.execute(Command::SetKeyframes {
            track,
            clip_id,
            keyframes,
        })
    }

    /// Removes the keyframe of `prop` at clip-relative time `t_rel`.
    pub fn remove_keyframe(
        &mut self,
        clip_id: ClipId,
        prop: KeyframeProp,
        t_rel: f64,
    ) -> Result<(), EditError> {
        let (track, clip) = self.locate(clip_id)?;
        let mut keyframes = clip.keyframes.clone();
        if !keyframes.remove(prop, t_rel) {
            return Err(EditError::InvalidRange(
                "その位置にキーフレームがありません".into(),
            ));
        }
        self.execute(Command::SetKeyframes {
            track,
            clip_id,
            keyframes,
        })
    }

    /// Removes every keyframe of `prop` from a clip (a no-op when
    /// there are none).
    pub fn clear_keyframes(
        &mut self,
        clip_id: ClipId,
        prop: KeyframeProp,
    ) -> Result<(), EditError> {
        let (track, clip) = self.locate(clip_id)?;
        if clip.keyframes.get(prop).is_empty() {
            return Ok(());
        }
        let mut keyframes = clip.keyframes.clone();
        keyframes.clear(prop);
        self.execute(Command::SetKeyframes {
            track,
            clip_id,
            keyframes,
        })
    }

    /// Replaces a text clip's properties.
    pub fn set_text_props(&mut self, clip_id: ClipId, props: TextProps) -> Result<(), EditError> {
        let (track, _) = self.locate(clip_id)?;
        self.execute(Command::SetTextProps {
            track,
            clip_id,
            props,
        })
    }

    /// Sets a clip's effects; values are clamped to their ranges
    /// (see [`Effects::clamped`]).
    pub fn set_effects(&mut self, clip_id: ClipId, effects: Effects) -> Result<(), EditError> {
        let (track, _) = self.locate(clip_id)?;
        self.execute(Command::SetEffects {
            track,
            clip_id,
            effects,
        })
    }

    /// Changes a clip's playback speed, keeping its source range:
    /// the timeline duration becomes `old_duration * old_speed /
    /// new_speed`, keyframe times scale with it, and fades are
    /// clamped. Rejected when the new duration would overlap a
    /// neighbour, when `speed` is outside
    /// [`MIN_SPEED`]..=[`MAX_SPEED`], or for text clips. Image clips
    /// are allowed (their source range is unbounded).
    pub fn set_speed(&mut self, clip_id: ClipId, speed: f64) -> Result<(), EditError> {
        let (track, clip) = self.locate(clip_id)?;
        if clip.is_text() {
            return Err(EditError::InvalidRange(
                "テキストクリップの速度は変更できません".into(),
            ));
        }
        if !speed.is_finite() || !(MIN_SPEED..=MAX_SPEED).contains(&speed) {
            return Err(EditError::InvalidRange(format!(
                "速度は{MIN_SPEED}〜{MAX_SPEED}倍です"
            )));
        }
        // With a speed ramp, scaling the static speed scales the
        // whole curve: keyframe values multiply by the ratio and
        // their times divide by it, preserving the source span.
        let ratio = speed / clip.speed;
        let duration = clip.duration / ratio;
        let mut keyframes = clip.keyframes.scaled_times(duration / clip.duration);
        for k in keyframes.speed.iter_mut() {
            k.v = (k.v * ratio).clamp(MIN_SPEED, MAX_SPEED);
        }
        let (fi, fo) = clamp_fades(duration, clip.audio_fade_in, clip.audio_fade_out);
        self.execute(Command::SetSpeed {
            track,
            clip_id,
            speed,
            duration,
            keyframes,
            audio_fade_in: fi,
            audio_fade_out: fo,
        })
    }

    /// Sets a clip's audio fade lengths (seconds), each clamped to
    /// 0..=duration/2.
    pub fn set_audio_fades(
        &mut self,
        clip_id: ClipId,
        fade_in: f64,
        fade_out: f64,
    ) -> Result<(), EditError> {
        if !fade_in.is_finite() || !fade_out.is_finite() {
            return Err(EditError::InvalidRange("フェード長が不正です".into()));
        }
        let (track, clip) = self.locate(clip_id)?;
        let (fi, fo) = clamp_fades(clip.duration, fade_in, fade_out);
        self.execute(Command::SetAudioFades {
            track,
            clip_id,
            audio_fade_in: fi,
            audio_fade_out: fo,
        })
    }

    // ---------- transitions ----------

    /// Adds a transition centred on `cut_time` on `track`. Two clips
    /// must be adjacent at the cut; an existing transition at the
    /// same cut is replaced (its id is kept and returned).
    /// Toggles reverse playback for a media clip.
    pub fn set_reverse(&mut self, clip_id: ClipId, reverse: bool) -> Result<(), EditError> {
        let (track, _) = self.locate(clip_id)?;
        self.execute(Command::SetReverse {
            track,
            clip_id,
            reverse,
        })
    }

    /// Freezes a media clip at a source instant (`None` unfreezes).
    /// The clip duration then trims freely and audio is silent.
    pub fn set_freeze(&mut self, clip_id: ClipId, freeze_at: Option<f64>) -> Result<(), EditError> {
        if let Some(f) = freeze_at {
            if !f.is_finite() || f < 0.0 {
                return Err(EditError::InvalidRange("フリーズ位置が不正です".into()));
            }
        }
        let (track, _) = self.locate(clip_id)?;
        self.execute(Command::SetFreeze {
            track,
            clip_id,
            freeze_at,
        })
    }

    pub fn add_transition(
        &mut self,
        track: TrackId,
        cut_time: f64,
        duration: f64,
        kind: TransitionKind,
    ) -> Result<TransitionId, EditError> {
        let existing = self
            .project
            .transitions
            .iter()
            .find(|tr| tr.track_id == track && (tr.cut_time - cut_time).abs() <= EPS)
            .map(|tr| tr.id);
        let id = match existing {
            Some(id) => id,
            None => TransitionId(self.project.alloc_id()),
        };
        self.execute(Command::UpsertTransition {
            transition: Transition {
                id,
                track_id: track,
                cut_time,
                duration,
                kind,
            },
        })?;
        Ok(id)
    }

    pub fn remove_transition(&mut self, id: TransitionId) -> Result<(), EditError> {
        self.execute(Command::RemoveTransition { id })
    }

    pub fn set_transition(
        &mut self,
        id: TransitionId,
        duration: f64,
        kind: TransitionKind,
    ) -> Result<(), EditError> {
        self.execute(Command::SetTransition { id, duration, kind })
    }

    // ---------- markers ----------

    /// Adds a marker at time `t`, keeping markers sorted. Returns
    /// the marker's index.
    pub fn add_marker(&mut self, t: f64, name: impl Into<String>) -> Result<usize, EditError> {
        self.add_marker_inner(Marker::new(t, name))
    }

    pub fn add_marker_with_color(
        &mut self,
        t: f64,
        name: impl Into<String>,
        color: [u8; 4],
    ) -> Result<usize, EditError> {
        self.add_marker_inner(Marker {
            t,
            name: name.into(),
            color,
        })
    }

    fn add_marker_inner(&mut self, mut marker: Marker) -> Result<usize, EditError> {
        if !marker.t.is_finite() || marker.t < -EPS {
            return Err(EditError::InvalidRange("マーカー位置が不正です".into()));
        }
        marker.t = marker.t.max(0.0);
        let index = self.project.markers.partition_point(|m| m.t <= marker.t);
        self.execute(Command::AddMarker { marker, index })?;
        Ok(index)
    }

    pub fn remove_marker(&mut self, index: usize) -> Result<(), EditError> {
        self.execute(Command::RemoveMarker { index })
    }

    /// Removes the marker at time `t` (within [`EPS`]).
    pub fn remove_marker_at(&mut self, t: f64) -> Result<(), EditError> {
        let index = self
            .project
            .markers
            .iter()
            .position(|m| (m.t - t).abs() <= EPS)
            .ok_or(EditError::MarkerNotFound)?;
        self.remove_marker(index)
    }

    pub fn rename_marker(
        &mut self,
        index: usize,
        name: impl Into<String>,
    ) -> Result<(), EditError> {
        let mut marker = self
            .project
            .markers
            .get(index)
            .cloned()
            .ok_or(EditError::MarkerNotFound)?;
        marker.name = name.into();
        self.execute(Command::SetMarker { index, marker })
    }

    pub fn set_marker_color(&mut self, index: usize, color: [u8; 4]) -> Result<(), EditError> {
        let mut marker = self
            .project
            .markers
            .get(index)
            .cloned()
            .ok_or(EditError::MarkerNotFound)?;
        marker.color = color;
        self.execute(Command::SetMarker { index, marker })
    }

    // ---------- project settings ----------

    /// Changes the canvas size / frame rate. Clip positions and
    /// transforms (absolute project pixels) are left untouched.
    pub fn set_project_settings(
        &mut self,
        width: u32,
        height: u32,
        fps: f64,
    ) -> Result<(), EditError> {
        self.execute(Command::SetProjectSettings { width, height, fps })
    }

    // ---------- motion tracks ----------

    /// Stores an analysed motion track as a single undo step.
    /// `track.id` must come from [`Project::alloc_id`] and its
    /// source clip must still exist (it may have been deleted while
    /// the analysis ran in the background). Returns the track id.
    pub fn add_motion_track(&mut self, track: MotionTrack) -> Result<u64, EditError> {
        if track.points.is_empty() || track.points.len() > 2 {
            return Err(EditError::InvalidRange("追跡点は1点または2点です".into()));
        }
        let id = track.id;
        let index = self.project.motion_tracks.len();
        self.execute(Command::InsertMotionTrack { track, index })?;
        Ok(id)
    }

    /// Removes a motion track as a single undo step, returning it.
    pub fn remove_motion_track(&mut self, id: u64) -> Result<MotionTrack, EditError> {
        let removed =
            self.project.motion_track(id).cloned().ok_or_else(|| {
                EditError::InvalidRange("モーショントラックが見つかりません".into())
            })?;
        self.execute(Command::RemoveMotionTrack { id })?;
        Ok(removed)
    }

    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }
}
