use ves_core::io::*;
use ves_core::*;

fn editor_with_video() -> (Editor, TrackId, MediaId) {
    let mut editor = Editor::new(Project::new("test", 1920, 1080, 30.0));
    let media = editor.add_media("clip.mp4", MediaKind::Video, 60.0, 1920, 1080, 30.0, true);
    let v1 = editor.project.tracks[0].id;
    (editor, v1, media)
}

fn add(editor: &mut Editor, track: TrackId, media: MediaId, start: f64, dur: f64) -> ClipId {
    editor
        .add_clip(
            track,
            NewClip {
                media_id: media,
                timeline_start: start,
                source_in: 0.0,
                duration: dur,
            },
        )
        .unwrap()
}

#[test]
fn add_and_evaluate() {
    let (mut editor, v1, media) = editor_with_video();
    let clip = add(&mut editor, v1, media, 2.0, 5.0);
    let eval = evaluate(&editor.project, 3.5);
    let v1_eval = eval.iter().find(|e| e.track_id == v1).unwrap();
    let shown = v1_eval.clip.as_ref().unwrap();
    assert_eq!(shown.clip_id, clip);
    assert!((shown.source_time - 1.5).abs() < 1e-9);
    // Before the clip and after it: nothing.
    assert!(evaluate(&editor.project, 1.0)
        .iter()
        .find(|e| e.track_id == v1)
        .unwrap()
        .clip
        .is_none());
    assert!(evaluate(&editor.project, 7.0)
        .iter()
        .find(|e| e.track_id == v1)
        .unwrap()
        .clip
        .is_none());
    assert!((editor.project.duration() - 7.0).abs() < 1e-9);
}

#[test]
fn overlap_is_rejected_but_touching_is_ok() {
    let (mut editor, v1, media) = editor_with_video();
    add(&mut editor, v1, media, 0.0, 5.0);
    // Touching at the boundary is fine.
    add(&mut editor, v1, media, 5.0, 5.0);
    // Overlapping the first clip is not.
    let err = editor.add_clip(
        v1,
        NewClip {
            media_id: media,
            timeline_start: 4.0,
            source_in: 0.0,
            duration: 2.0,
        },
    );
    assert!(matches!(err, Err(EditError::Overlap { .. })));
    // Moving into a neighbour is rejected too.
    let second = editor.project.track(v1).unwrap().clips[1].id;
    assert!(matches!(
        editor.move_clip(v1, second, 4.5),
        Err(EditError::Overlap { .. })
    ));
}

#[test]
fn split_produces_two_continuous_clips() {
    let (mut editor, v1, media) = editor_with_video();
    let clip = editor
        .add_clip(
            v1,
            NewClip {
                media_id: media,
                timeline_start: 0.0,
                source_in: 10.0,
                duration: 8.0,
            },
        )
        .unwrap();
    let right = editor.split_clip(v1, clip, 3.0).unwrap();
    let track = editor.project.track(v1).unwrap();
    assert_eq!(track.clips.len(), 2);
    let left = track.clip(clip).unwrap();
    let right_clip = track.clip(right).unwrap();
    assert!((left.duration - 3.0).abs() < 1e-9);
    assert!((right_clip.timeline_start - 3.0).abs() < 1e-9);
    assert!((right_clip.source_in - 13.0).abs() < 1e-9);
    assert!((right_clip.duration - 5.0).abs() < 1e-9);
    // Continuity of source time across the cut.
    let eval = evaluate(&editor.project, 3.0);
    let shown = eval
        .iter()
        .find(|e| e.track_id == v1)
        .unwrap()
        .clip
        .as_ref()
        .unwrap();
    assert!((shown.source_time - 13.0).abs() < 1e-9);
}

#[test]
fn split_at_edges_is_rejected() {
    let (mut editor, v1, media) = editor_with_video();
    let clip = add(&mut editor, v1, media, 2.0, 4.0);
    assert!(matches!(
        editor.split_clip(v1, clip, 2.0),
        Err(EditError::SplitOutsideClip)
    ));
    assert!(matches!(
        editor.split_clip(v1, clip, 6.0),
        Err(EditError::SplitOutsideClip)
    ));
    assert!(matches!(
        editor.split_clip(v1, clip, 10.0),
        Err(EditError::SplitOutsideClip)
    ));
}

#[test]
fn trim_head_moves_source_in_with_start() {
    let (mut editor, v1, media) = editor_with_video();
    let clip = editor
        .add_clip(
            v1,
            NewClip {
                media_id: media,
                timeline_start: 0.0,
                source_in: 5.0,
                duration: 10.0,
            },
        )
        .unwrap();
    editor.trim_head(v1, clip, 2.0).unwrap();
    let c = editor.project.track(v1).unwrap().clip(clip).unwrap();
    assert!((c.timeline_start - 2.0).abs() < 1e-9);
    assert!((c.source_in - 7.0).abs() < 1e-9);
    assert!((c.duration - 8.0).abs() < 1e-9);
    // Extending the head back is allowed while source remains.
    editor.trim_head(v1, clip, 0.0).unwrap();
    let c = editor.project.track(v1).unwrap().clip(clip).unwrap();
    assert!((c.source_in - 5.0).abs() < 1e-9);
    // Beyond the source start is not.
    assert!(editor.trim_head(v1, clip, -6.0).is_err());
}

#[test]
fn trim_tail_and_source_bounds() {
    let (mut editor, v1, media) = editor_with_video();
    let clip = add(&mut editor, v1, media, 0.0, 10.0);
    editor.trim_tail(v1, clip, 4.0).unwrap();
    let c = editor.project.track(v1).unwrap().clip(clip).unwrap();
    assert!((c.duration - 4.0).abs() < 1e-9);
    // Media is 60s; ending at 61s exceeds the source.
    assert!(editor.trim_tail(v1, clip, 61.0).is_err());
    // Zero/negative duration is invalid.
    assert!(editor.trim_tail(v1, clip, 0.0).is_err());
}

#[test]
fn ripple_delete_closes_the_gap() {
    let (mut editor, v1, media) = editor_with_video();
    let a = add(&mut editor, v1, media, 0.0, 3.0);
    let b = add(&mut editor, v1, media, 3.0, 2.0);
    let c = add(&mut editor, v1, media, 6.0, 4.0);
    editor.ripple_delete(v1, b).unwrap();
    let track = editor.project.track(v1).unwrap();
    assert_eq!(track.clips.len(), 2);
    assert!(track.clip(a).is_some());
    let c_clip = track.clip(c).unwrap();
    assert!((c_clip.timeline_start - 4.0).abs() < 1e-9);
    assert!((editor.project.duration() - 8.0).abs() < 1e-9);
}

/// Project equality ignoring `next_id`: undo must not roll the id
/// counter back (ids have to stay unique), so it legitimately differs.
fn same_project(a: &Project, b: &Project) -> bool {
    a.name == b.name
        && a.width == b.width
        && a.height == b.height
        && a.fps == b.fps
        && a.media == b.media
        && a.tracks == b.tracks
}

#[test]
fn undo_redo_round_trip() {
    let (mut editor, v1, media) = editor_with_video();
    let a = add(&mut editor, v1, media, 0.0, 3.0);
    let b = add(&mut editor, v1, media, 3.0, 2.0);
    editor.split_clip(v1, a, 1.0).unwrap();
    editor.ripple_delete(v1, b).unwrap();
    let snapshot = editor.project.clone();

    // Undo everything, then redo everything: the project must match.
    while editor.undo().unwrap() {}
    assert_eq!(editor.project.track(v1).unwrap().clips.len(), 0);
    while editor.redo().unwrap() {}
    assert!(same_project(&editor.project, &snapshot));
}

#[test]
fn undo_of_split_restores_original() {
    let (mut editor, v1, media) = editor_with_video();
    let clip = add(&mut editor, v1, media, 0.0, 8.0);
    let before = editor.project.clone();
    editor.split_clip(v1, clip, 3.0).unwrap();
    editor.undo().unwrap();
    assert!(same_project(&editor.project, &before));
}

#[test]
fn move_between_tracks_and_undo() {
    let (mut editor, v1, media) = editor_with_video();
    let v2 = editor.project.tracks[1].id;
    let clip = add(&mut editor, v1, media, 1.0, 4.0);
    editor.move_clip_to_track(v1, v2, clip, 2.0).unwrap();
    assert!(editor.project.track(v1).unwrap().clips.is_empty());
    let moved = editor.project.track(v2).unwrap().clip(clip).unwrap();
    assert!((moved.timeline_start - 2.0).abs() < 1e-9);
    editor.undo().unwrap();
    let back = editor.project.track(v1).unwrap().clip(clip).unwrap();
    assert!((back.timeline_start - 1.0).abs() < 1e-9);
}

#[test]
fn locked_track_rejects_edits() {
    let (mut editor, v1, media) = editor_with_video();
    let clip = add(&mut editor, v1, media, 0.0, 4.0);
    editor.set_track_flags(v1, true, false, false).unwrap();
    assert!(matches!(
        editor.remove_clip(v1, clip),
        Err(EditError::LockedTrack(_))
    ));
    assert!(matches!(
        editor.split_clip(v1, clip, 2.0),
        Err(EditError::LockedTrack(_))
    ));
}

#[test]
fn hidden_and_muted_tracks_evaluate_to_nothing() {
    let (mut editor, v1, media) = editor_with_video();
    add(&mut editor, v1, media, 0.0, 4.0);
    editor.set_track_flags(v1, false, false, true).unwrap();
    let eval = evaluate(&editor.project, 1.0);
    assert!(eval
        .iter()
        .find(|e| e.track_id == v1)
        .unwrap()
        .clip
        .is_none());
    assert!(top_video_clip_at(&editor.project, 1.0).is_none());
}

#[test]
fn kind_mismatch_is_rejected() {
    let (mut editor, v1, _media) = editor_with_video();
    let audio_only = editor.add_media("song.mp3", MediaKind::Audio, 30.0, 0, 0, 0.0, true);
    let err = editor.add_clip(
        v1,
        NewClip {
            media_id: audio_only,
            timeline_start: 0.0,
            source_in: 0.0,
            duration: 5.0,
        },
    );
    assert!(matches!(err, Err(EditError::KindMismatch)));
    // The same media fits an audio track.
    let a1 = editor.project.tracks[2].id;
    editor
        .add_clip(
            a1,
            NewClip {
                media_id: audio_only,
                timeline_start: 0.0,
                source_in: 0.0,
                duration: 5.0,
            },
        )
        .unwrap();
}

#[test]
fn image_clips_have_unbounded_duration() {
    let (mut editor, v1, _media) = editor_with_video();
    let image = editor.add_media("photo.png", MediaKind::Image, 0.0, 800, 600, 0.0, false);
    editor
        .add_clip(
            v1,
            NewClip {
                media_id: image,
                timeline_start: 0.0,
                source_in: 0.0,
                duration: 120.0,
            },
        )
        .unwrap();
}

#[test]
fn json_round_trip_preserves_project() {
    let (mut editor, v1, media) = editor_with_video();
    let clip = add(&mut editor, v1, media, 1.5, 4.25);
    editor.set_clip_props(v1, clip, 0.5, 0.75).unwrap();
    let json = project_to_json(&editor.project).unwrap();
    let restored = project_from_json(&json).unwrap();
    assert_eq!(restored, editor.project);
}

#[test]
fn save_load_and_autosave_recovery() {
    let dir = std::env::temp_dir().join("ves-core-test-autosave");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("proj.kirihari");
    let (mut editor, v1, media) = editor_with_video();
    add(&mut editor, v1, media, 0.0, 3.0);
    save_project(&editor.project, &path).unwrap();
    let loaded = load_project(&path).unwrap();
    assert_eq!(loaded, editor.project);
    // No autosave yet: no recovery.
    assert!(find_recovery(&path).is_none());
    // Autosave written after the save: recovery is offered.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let auto = save_autosave(&editor.project, &path).unwrap();
    assert_eq!(auto, autosave_path(&path));
    assert_eq!(find_recovery(&path), Some(auto));
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn autosave_decision_logic() {
    use std::time::Duration;
    assert!(should_autosave(
        true,
        Duration::from_secs(31),
        AUTOSAVE_INTERVAL
    ));
    assert!(!should_autosave(
        true,
        Duration::from_secs(10),
        AUTOSAVE_INTERVAL
    ));
    assert!(!should_autosave(
        false,
        Duration::from_secs(60),
        AUTOSAVE_INTERVAL
    ));
}

#[test]
fn split_all_at_cuts_every_track() {
    let (mut editor, v1, media) = editor_with_video();
    let v2 = editor.project.tracks[1].id;
    add(&mut editor, v1, media, 0.0, 10.0);
    add(&mut editor, v2, media, 2.0, 10.0);
    let count = editor.split_all_at(5.0).unwrap();
    assert_eq!(count, 2);
    assert_eq!(editor.project.track(v1).unwrap().clips.len(), 2);
    assert_eq!(editor.project.track(v2).unwrap().clips.len(), 2);
}

#[test]
fn props_validation() {
    let (mut editor, v1, media) = editor_with_video();
    let clip = add(&mut editor, v1, media, 0.0, 4.0);
    assert!(editor.set_clip_props(v1, clip, -1.0, 1.0).is_err());
    assert!(editor.set_clip_props(v1, clip, 1.0, 1.5).is_err());
    editor.set_clip_props(v1, clip, 0.0, 0.0).unwrap();
}
