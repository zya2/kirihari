//! Motion-tracking model tests: two-point transform, applying a
//! track to a clip (replacement range, offset, scale/rotation
//! bases), RDP decimation error bounds and caps, and project JSON
//! compatibility (pre-tracking files without `motion_tracks`).

use ves_core::io::{project_from_json, project_to_json};
use ves_core::*;

fn approx(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol
}

fn sample(t: f64, x: f64, y: f64) -> TrackingSample {
    TrackingSample {
        t,
        x,
        y,
        scale: 1.0,
        rotation_deg: 0.0,
        confidence: 0.9,
    }
}

fn track(samples: Vec<TrackingSample>) -> MotionTrack {
    MotionTrack {
        id: 99,
        source_clip_id: ClipId(1),
        points: vec![[0.0, 0.0]],
        template_size: 96.0,
        search_range: 64.0,
        start_time: samples.first().map(|s| s.t).unwrap_or(0.0),
        samples,
    }
}

#[test]
fn two_point_transform_known_values() {
    // Identity.
    let (mid, scale, rot) =
        two_point_transform([[-50.0, 0.0], [50.0, 0.0]], [[-50.0, 0.0], [50.0, 0.0]]);
    assert_eq!(mid, [0.0, 0.0]);
    assert!(approx(scale, 1.0, 1e-12));
    assert!(approx(rot, 0.0, 1e-12));

    // Pure translation: midpoint moves, scale/rotation unchanged.
    let (mid, scale, rot) =
        two_point_transform([[-50.0, 0.0], [50.0, 0.0]], [[70.0, -30.0], [170.0, -30.0]]);
    assert_eq!(mid, [120.0, -30.0]);
    assert!(approx(scale, 1.0, 1e-12));
    assert!(approx(rot, 0.0, 1e-12));

    // Double size about a moved centre.
    let (mid, scale, rot) =
        two_point_transform([[-50.0, 0.0], [50.0, 0.0]], [[-90.0, 10.0], [110.0, 10.0]]);
    assert_eq!(mid, [10.0, 10.0]);
    assert!(approx(scale, 2.0, 1e-12), "scale {scale}");
    assert!(approx(rot, 0.0, 1e-12));

    // Clockwise 90° on screen (y down): +x axis rotates to +y.
    let (mid, scale, rot) =
        two_point_transform([[0.0, -50.0], [0.0, 50.0]], [[-50.0, 0.0], [50.0, 0.0]]);
    // Initial direction is +y (down), current is +x (right): that is
    // 90° counter-clockwise on screen.
    assert_eq!(mid, [0.0, 0.0]);
    assert!(approx(scale, 1.0, 1e-12));
    assert!(approx(rot, -90.0, 1e-9), "rot {rot}");

    let (_, _, rot) = two_point_transform([[-50.0, 0.0], [50.0, 0.0]], [[0.0, -50.0], [0.0, 50.0]]);
    assert!(approx(rot, 90.0, 1e-9), "rot {rot}");

    // 30° clockwise + 1.5x, constructed analytically.
    let a = 30f64.to_radians();
    let half = 75.0; // 50 * 1.5
    let d = [half * a.cos(), half * a.sin()];
    let (mid, scale, rot) = two_point_transform(
        [[-50.0, 0.0], [50.0, 0.0]],
        [[200.0 - d[0], 100.0 - d[1]], [200.0 + d[0], 100.0 + d[1]]],
    );
    assert!(approx(mid[0], 200.0, 1e-9) && approx(mid[1], 100.0, 1e-9));
    assert!(approx(scale, 1.5, 1e-12), "scale {scale}");
    assert!(approx(rot, 30.0, 1e-9), "rot {rot}");

    // Wrap: 170° -> -170° direction change is +20°, not -340°.
    let dir = |deg: f64| {
        let r = deg.to_radians();
        [
            [-50.0 * r.cos(), -50.0 * r.sin()],
            [50.0 * r.cos(), 50.0 * r.sin()],
        ]
    };
    let (_, _, rot) = two_point_transform(dir(170.0), dir(-170.0));
    assert!(approx(rot, 20.0, 1e-9), "rot {rot}");

    // Degenerate pairs never produce NaN.
    let (mid, scale, rot) =
        two_point_transform([[5.0, 5.0], [5.0, 5.0]], [[0.0, 0.0], [10.0, 0.0]]);
    assert_eq!(mid, [5.0, 0.0]);
    assert_eq!((scale, rot), (1.0, 0.0));
    let (_, scale, rot) =
        two_point_transform([[-50.0, 0.0], [50.0, 0.0]], [[3.0, 4.0], [3.0, 4.0]]);
    assert_eq!((scale, rot), (0.0, 0.0));
}

#[test]
fn apply_writes_position_keyframes_with_offset_and_range_filter() {
    // Target clip at timeline 2..6 s.
    let mut clip = Clip::new_media(ClipId(7), MediaId(3), 2.0, 0.0, 4.0);
    // Pre-existing hand keyframes: one before, two inside, one after
    // the applied span (clip-relative 1.0..3.0).
    clip.keyframes
        .set(KeyframeProp::PosX, 0.5, -111.0, Interp::Linear);
    clip.keyframes
        .set(KeyframeProp::PosX, 1.5, 999.0, Interp::Linear);
    clip.keyframes
        .set(KeyframeProp::PosX, 3.0, 888.0, Interp::Linear);
    clip.keyframes
        .set(KeyframeProp::PosX, 3.5, 222.0, Interp::Linear);
    clip.keyframes
        .set(KeyframeProp::PosY, 2.0, 777.0, Interp::Linear);
    // Opacity keyframes must never be touched by a position apply.
    clip.keyframes
        .set(KeyframeProp::Opacity, 2.0, 0.5, Interp::Linear);

    let samples: Vec<TrackingSample> = (0..=20)
        .map(|i| {
            let t = 3.0 + i as f64 * 0.1; // timeline 3.0..5.0 -> rel 1.0..3.0
            sample(t, (t - 3.0) * 100.0, (t - 3.0) * -50.0)
        })
        .chain([sample(1.0, 0.0, 0.0), sample(9.0, 0.0, 0.0)]) // out of range
        .collect();
    let report = apply_motion_track(&mut clip, &track(samples), [10.0, -80.0], false, false);

    assert_eq!(report.samples_in_range, 21);
    assert_eq!(report.samples_out_of_range, 2);
    assert_eq!(report.replaced_range, Some((1.0, 3.0)));
    // Inside-span pos_x (1.5, 3.0) + pos_y (2.0) replaced.
    assert_eq!(report.replaced_pos, 3);
    assert_eq!(report.keyframes_replaced(), 3);
    // Straight-line motion decimates to the two endpoints.
    assert_eq!(report.pos_keyframes, 2);
    assert!(report.max_position_error_px <= 1.0);

    let xs = &clip.keyframes.pos_x;
    assert_eq!(xs.len(), 4, "{xs:?}");
    assert_eq!((xs[0].t, xs[0].v), (0.5, -111.0)); // before: kept
    assert_eq!((xs[1].t, xs[1].v), (1.0, 10.0)); // sample 0 + offset
    assert_eq!((xs[2].t, xs[2].v), (3.0, 210.0)); // sample 20 + offset
    assert_eq!((xs[3].t, xs[3].v), (3.5, 222.0)); // after: kept
    let ys = &clip.keyframes.pos_y;
    assert_eq!(ys.len(), 2);
    assert_eq!((ys[0].t, ys[0].v), (1.0, -80.0));
    assert_eq!((ys[1].t, ys[1].v), (3.0, -180.0));
    assert_eq!(clip.keyframes.opacity.len(), 1);
    assert!(clip.keyframes.scale.is_empty());
    assert!(clip.keyframes.rotation.is_empty());
    // transform_at follows the applied path mid-span.
    let tr = clip.transform_at(4.0); // rel 2.0
    assert!(
        approx(tr.x, 110.0, 1e-9) && approx(tr.y, -130.0, 1e-9),
        "{tr:?}"
    );
}

#[test]
fn apply_scale_and_rotation_use_static_base() {
    let mut clip = Clip::new_media(ClipId(7), MediaId(3), 0.0, 0.0, 2.0);
    clip.transform.scale = 0.5;
    clip.transform.rotation_deg = 15.0;
    clip.keyframes
        .set(KeyframeProp::Scale, 1.0, 9.0, Interp::Linear);

    let samples: Vec<TrackingSample> = (0..=20)
        .map(|i| {
            let u = i as f64 / 20.0;
            TrackingSample {
                t: u * 2.0,
                x: 0.0,
                y: 0.0,
                scale: 1.0 + u,         // 1.0 -> 2.0
                rotation_deg: u * 40.0, // 0 -> 40
                confidence: 1.0,
            }
        })
        .collect();
    let mut tr = track(samples);
    tr.points = vec![[-50.0, 0.0], [50.0, 0.0]];
    let report = apply_motion_track(&mut clip, &tr, [0.0, 0.0], true, true);

    assert_eq!(report.replaced_scale, 1);
    // Linear ramps decimate to endpoints.
    assert_eq!(report.scale_keyframes, 2);
    assert_eq!(report.rotation_keyframes, 2);
    assert_eq!(clip.keyframes.scale[0].v, 0.5); // 0.5 * 1.0
    assert_eq!(clip.keyframes.scale[1].v, 1.0); // 0.5 * 2.0
    assert_eq!(clip.keyframes.rotation[0].v, 15.0); // 15 + 0
    assert_eq!(clip.keyframes.rotation[1].v, 55.0); // 15 + 40
                                                    // Static transform untouched.
    assert_eq!(clip.transform.scale, 0.5);
    assert_eq!(clip.transform.rotation_deg, 15.0);
    let at = clip.transform_at(1.0);
    assert!(approx(at.scale, 0.75, 1e-9) && approx(at.rotation_deg, 35.0, 1e-9));
}

#[test]
fn decimation_keeps_error_within_tolerance_and_caps_count() {
    // Curved path: circle arc, 30 fps for 10 s = 301 samples.
    let mut clip = Clip::new_media(ClipId(7), MediaId(3), 0.0, 0.0, 10.0);
    let samples: Vec<TrackingSample> = (0..=300)
        .map(|i| {
            let t = i as f64 / 30.0;
            let a = t * 0.5;
            sample(t, 400.0 * a.cos(), 300.0 * a.sin())
        })
        .collect();
    let report = apply_motion_track(&mut clip, &track(samples.clone()), [0.0, 0.0], false, false);
    eprintln!(
        "arc: {} samples -> {} pos keyframes, max err {:.4}px",
        samples.len(),
        report.pos_keyframes,
        report.max_position_error_px
    );
    assert!(report.pos_keyframes < samples.len() / 3);
    assert!(report.pos_keyframes <= TRACKING_MAX_KEYFRAMES_PER_PROPERTY);
    assert!(
        report.max_position_error_px <= TRACKING_DEFAULT_POSITION_TOLERANCE_PX + 1e-9,
        "err {}",
        report.max_position_error_px
    );
    // Independently verify via transform_at at every sample time.
    for s in &samples {
        let tr = clip.transform_at(s.t);
        let err = (tr.x - s.x).hypot(tr.y - s.y);
        assert!(err <= 1.0 + 1e-9, "t={} err={err}", s.t);
    }

    // Pathological jitter: alternating ±30 px every frame for 60 s
    // at 60 fps (3601 samples). The 160 cap must hold even though
    // the 1 px tolerance cannot.
    let mut clip = Clip::new_media(ClipId(7), MediaId(3), 0.0, 0.0, 60.0);
    let samples: Vec<TrackingSample> = (0..=3600)
        .map(|i| {
            let t = i as f64 / 60.0;
            let x = if i % 2 == 0 { 30.0 } else { -30.0 };
            sample(t, x, (i % 3) as f64 * 20.0 - 20.0)
        })
        .collect();
    let report = apply_motion_track(&mut clip, &track(samples), [0.0, 0.0], true, true);
    eprintln!(
        "jitter: pos={} scale={} rot={} max_pos_err={:.2}px",
        report.pos_keyframes,
        report.scale_keyframes,
        report.rotation_keyframes,
        report.max_position_error_px
    );
    assert!(report.pos_keyframes <= TRACKING_MAX_KEYFRAMES_PER_PROPERTY);
    assert!(report.scale_keyframes <= TRACKING_MAX_KEYFRAMES_PER_PROPERTY);
    assert!(report.rotation_keyframes <= TRACKING_MAX_KEYFRAMES_PER_PROPERTY);
    assert_eq!(clip.keyframes.pos_x.len(), report.pos_keyframes);
    // The cap forced a real deviation and the report says so.
    assert!(report.max_position_error_px > 1.0);
}

#[test]
fn apply_with_no_samples_in_range_changes_nothing() {
    let mut clip = Clip::new_media(ClipId(7), MediaId(3), 5.0, 0.0, 2.0);
    clip.keyframes
        .set(KeyframeProp::PosX, 1.0, 42.0, Interp::Linear);
    let report = apply_motion_track(
        &mut clip,
        &track(vec![sample(0.0, 1.0, 2.0), sample(100.0, 3.0, 4.0)]),
        [0.0, 0.0],
        true,
        true,
    );
    assert_eq!(report.samples_in_range, 0);
    assert_eq!(report.samples_out_of_range, 2);
    assert_eq!(report.replaced_range, None);
    assert_eq!(report.keyframes_written(), 0);
    assert_eq!(clip.keyframes.pos_x.len(), 1);
    assert_eq!(clip.keyframes.pos_x[0].v, 42.0);

    // Single in-range sample writes one keyframe per property.
    let report = apply_motion_track(
        &mut clip,
        &track(vec![sample(6.0, 10.0, 20.0)]),
        [1.0, 2.0],
        false,
        false,
    );
    assert_eq!(report.samples_in_range, 1);
    assert_eq!(report.pos_keyframes, 1);
    assert_eq!(clip.keyframes.pos_x.len(), 1); // old one at same t replaced
    assert_eq!(clip.keyframes.pos_x[0].v, 11.0);
    assert_eq!(clip.keyframes.pos_y[0].v, 22.0);
}

#[test]
fn old_project_json_without_motion_tracks_loads() {
    // A v0.7.0-shaped project file: no `motion_tracks` field.
    let json = r#"{
        "name": "旧プロジェクト",
        "width": 1920,
        "height": 1080,
        "fps": 30.0,
        "media": [],
        "tracks": [],
        "transitions": [],
        "markers": [],
        "use_proxies": true,
        "next_id": 5
    }"#;
    let project = project_from_json(json).unwrap();
    assert!(project.motion_tracks.is_empty());
    assert_eq!(project.next_id, 5);

    // Round-trip with a track present.
    let mut project = Project::new("追跡あり", 1280, 720, 30.0);
    let id = project.alloc_id();
    project.motion_tracks.push(MotionTrack {
        id,
        source_clip_id: ClipId(42),
        points: vec![[-100.0, 50.0], [100.0, 50.0]],
        template_size: 96.0,
        search_range: 64.0,
        start_time: 1.5,
        samples: vec![
            TrackingSample {
                t: 1.5,
                x: 0.0,
                y: 50.0,
                scale: 1.0,
                rotation_deg: 0.0,
                confidence: 1.0,
            },
            TrackingSample {
                t: 2.5,
                x: 30.0,
                y: 40.0,
                scale: 1.2,
                rotation_deg: -5.0,
                confidence: 0.87,
            },
        ],
    });
    let text = project_to_json(&project).unwrap();
    assert!(text.contains("motion_tracks"));
    let loaded = project_from_json(&text).unwrap();
    assert_eq!(loaded, project);
    let tr = loaded.motion_track(id).unwrap();
    assert!(tr.is_two_point());
    assert_eq!(tr.time_range(), Some((1.5, 2.5)));
    let mid = tr.sample_at(2.0).unwrap();
    assert!(approx(mid.x, 15.0, 1e-9) && approx(mid.scale, 1.1, 1e-9));
    assert_eq!(loaded.motion_tracks_for_clip(ClipId(42)).len(), 1);
    assert!(loaded.motion_tracks_for_clip(ClipId(1)).is_empty());
}

#[test]
fn editor_add_remove_motion_track_undo_redo() {
    let mut project = Project::new("追跡Undo", 1280, 720, 30.0);
    let clip_id = ClipId(project.alloc_id());
    project.tracks[0]
        .clips
        .push(Clip::new_media(clip_id, MediaId(1), 0.0, 0.0, 4.0));
    let mut editor = Editor::new(project);

    let mut tr = track(vec![sample(0.0, 0.0, 0.0), sample(1.0, 10.0, 5.0)]);
    tr.id = editor.project.alloc_id();
    tr.source_clip_id = clip_id;
    let id = editor.add_motion_track(tr.clone()).unwrap();
    assert_eq!(editor.project.motion_tracks, vec![tr.clone()]);
    assert!(editor.dirty);

    // Duplicate id and a vanished source clip are both refused
    // without touching the undo stack.
    assert!(editor.add_motion_track(tr.clone()).is_err());
    let mut orphan = tr.clone();
    orphan.id = editor.project.alloc_id();
    orphan.source_clip_id = ClipId(9999);
    assert!(editor.add_motion_track(orphan).is_err());
    assert_eq!(editor.project.motion_tracks.len(), 1);

    // One undo removes the stored analysis, redo restores it.
    assert!(editor.undo().unwrap());
    assert!(editor.project.motion_tracks.is_empty());
    assert!(editor.redo().unwrap());
    assert_eq!(editor.project.motion_tracks, vec![tr.clone()]);

    // Removal is likewise one undo step, restoring the same track.
    let removed = editor.remove_motion_track(id).unwrap();
    assert_eq!(removed, tr);
    assert!(editor.project.motion_tracks.is_empty());
    assert!(editor.remove_motion_track(id).is_err());
    assert!(editor.undo().unwrap());
    assert_eq!(editor.project.motion_tracks, vec![tr]);
}
