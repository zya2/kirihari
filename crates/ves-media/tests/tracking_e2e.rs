//! End-to-end motion-tracking tests with synthetic videos whose
//! subject trajectory is known exactly, so tracking error can be
//! measured in canvas pixels. Skips itself when ffmpeg/ffprobe are
//! not available.
//!
//! The subject is a textured disc rendered in Rust (texture fixed
//! in subject-local coordinates, so scale/rotation are rigid) and
//! encoded with libx264 through a rawvideo pipe.

use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use ves_core::*;
use ves_media::*;

fn tools_or_skip() -> Option<FfmpegTools> {
    match find_tools() {
        Ok(tools) => Some(tools),
        Err(_) => {
            eprintln!("ffmpeg not found; skipping tracking e2e test");
            None
        }
    }
}

fn test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ves-tracking-e2e-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn hash2(a: i64, b: i64) -> u32 {
    let mut h = (a.wrapping_mul(374_761_393) ^ b.wrapping_mul(668_265_263)) as u32;
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    h ^ (h >> 16)
}

/// Static background: dim gradient + block pattern (distractors
/// that must not attract the tracker).
fn background(width: usize, height: usize) -> Vec<u8> {
    let mut frame = vec![0u8; width * height * 3];
    for y in 0..height {
        for x in 0..width {
            let block = hash2((x / 32) as i64, (y / 32) as i64) % 25;
            let v = 28.0 + 30.0 * (x as f64 / width as f64) + block as f64;
            let i = (y * width + x) * 3;
            frame[i] = (v * 0.9) as u8;
            frame[i + 1] = v as u8;
            frame[i + 2] = (v * 1.15) as u8;
        }
    }
    frame
}

#[derive(Clone, Copy)]
struct Subject {
    centre: [f64; 2],
    scale: f64,
    rotation_deg: f64,
    radius: f64,
}

/// Renders one RGB frame: background + textured disc subject,
/// optional occluder bar `[x0, x1)`, brightness offset and
/// per-frame noise.
#[allow(clippy::too_many_arguments)]
fn render(
    base: &[u8],
    width: usize,
    height: usize,
    subject: Subject,
    brightness: f64,
    noise_amp: f64,
    frame_index: usize,
    occluder: Option<(f64, f64)>,
) -> Vec<u8> {
    let mut frame = base.to_vec();
    let rad = subject.rotation_deg.to_radians();
    let (sin, cos) = rad.sin_cos();
    let reach = subject.radius * subject.scale + 2.0;
    let x_lo = ((subject.centre[0] - reach).floor() as i64).clamp(0, width as i64 - 1) as usize;
    let x_hi = ((subject.centre[0] + reach).ceil() as i64).clamp(0, width as i64 - 1) as usize;
    let y_lo = ((subject.centre[1] - reach).floor() as i64).clamp(0, height as i64 - 1) as usize;
    let y_hi = ((subject.centre[1] + reach).ceil() as i64).clamp(0, height as i64 - 1) as usize;
    for y in y_lo..=y_hi {
        for x in x_lo..=x_hi {
            let dx = x as f64 - subject.centre[0];
            let dy = y as f64 - subject.centre[1];
            // Into subject-local coordinates (undo rotation/scale).
            let ux = (dx * cos + dy * sin) / subject.scale;
            let uy = (-dx * sin + dy * cos) / subject.scale;
            let r = ux.hypot(uy);
            if r > subject.radius {
                continue;
            }
            let gray = if r > subject.radius - 4.0 {
                35.0 // dark rim: a strong circular edge
            } else {
                let block = hash2((ux / 9.0).floor() as i64, (uy / 9.0).floor() as i64) % 165;
                75.0 + block as f64
            };
            let i = (y * width + x) * 3;
            frame[i] = gray.clamp(0.0, 255.0) as u8;
            frame[i + 1] = (gray * 0.93).clamp(0.0, 255.0) as u8;
            frame[i + 2] = (gray * 0.85).clamp(0.0, 255.0) as u8;
        }
    }
    if let Some((ox0, ox1)) = occluder {
        let x_lo = (ox0.floor() as i64).clamp(0, width as i64 - 1) as usize;
        let x_hi = (ox1.ceil() as i64).clamp(0, width as i64 - 1) as usize;
        for y in 0..height {
            for x in x_lo..=x_hi {
                let v = 22.0 + (hash2((x / 16) as i64, (y / 16) as i64) % 12) as f64;
                let i = (y * width + x) * 3;
                frame[i] = v as u8;
                frame[i + 1] = v as u8;
                frame[i + 2] = (v * 1.1) as u8;
            }
        }
    }
    if brightness != 0.0 || noise_amp > 0.0 {
        for y in 0..height {
            for x in 0..width {
                let noise = if noise_amp > 0.0 {
                    let h = hash2(
                        x as i64 * 31 + frame_index as i64 * 1_000_003,
                        y as i64 * 17 - frame_index as i64 * 97,
                    );
                    ((h % 2001) as f64 / 1000.0 - 1.0) * noise_amp
                } else {
                    0.0
                };
                let i = (y * width + x) * 3;
                for c in 0..3 {
                    frame[i + c] =
                        (frame[i + c] as f64 + brightness + noise).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
    frame
}

/// Encodes rendered frames to an mp4 via a rawvideo pipe.
fn encode(
    tools: &FfmpegTools,
    out: &std::path::Path,
    width: usize,
    height: usize,
    fps: f64,
    crf: u32,
    frames: &[Vec<u8>],
) {
    let mut child = tools
        .ffmpeg_command()
        .args(["-y", "-v", "error", "-nostdin"])
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24"])
        .args(["-s", &format!("{width}x{height}")])
        .args(["-r", &format!("{fps}")])
        .args(["-i", "pipe:0"])
        .args(["-c:v", "libx264", "-preset", "veryfast"])
        .args(["-crf", &crf.to_string(), "-pix_fmt", "yuv420p"])
        .arg(out)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for frame in frames {
            stdin.write_all(frame).unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "encode failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Builds frames for `duration` seconds at `fps`; `subject_at`
/// maps source time to the subject, `fx_at` to
/// `(brightness, noise_amp, occluder)`.
#[allow(clippy::too_many_arguments)]
fn make_video(
    tools: &FfmpegTools,
    out: &std::path::Path,
    width: usize,
    height: usize,
    fps: f64,
    duration: f64,
    crf: u32,
    subject_at: &dyn Fn(f64) -> Subject,
    fx_at: &dyn Fn(f64) -> (f64, f64, Option<(f64, f64)>),
) {
    let base = background(width, height);
    let count = (duration * fps).round() as usize + 1;
    let frames: Vec<Vec<u8>> = (0..count)
        .map(|i| {
            let t = i as f64 / fps;
            let (brightness, noise, occluder) = fx_at(t);
            render(
                &base,
                width,
                height,
                subject_at(t),
                brightness,
                noise,
                i,
                occluder,
            )
        })
        .collect();
    encode(tools, out, width, height, fps, crf, &frames);
}

fn media_for(path: &std::path::Path, width: u32, height: u32, duration: f64) -> Media {
    Media {
        id: MediaId(1),
        path: path.to_string_lossy().into_owned(),
        kind: MediaKind::Video,
        duration,
        width,
        height,
        fps: 30.0,
        has_audio: false,
        proxy_path: None,
    }
}

/// Error statistics of samples against a truth function returning
/// canvas-space centre.
fn error_stats(samples: &[TrackingSample], truth: &dyn Fn(f64) -> [f64; 2]) -> (f64, f64) {
    let mut sum = 0.0;
    let mut max = 0.0f64;
    for s in samples {
        let t = truth(s.t);
        let e = (s.x - t[0]).hypot(s.y - t[1]);
        sum += e;
        max = max.max(e);
    }
    (sum / samples.len().max(1) as f64, max)
}

const W: usize = 640;
const H: usize = 360;

fn curved_centre(t: f64) -> [f64; 2] {
    [140.0 + 120.0 * t, 180.0 + 70.0 * (t * 2.2).sin()]
}

fn curved_video(tools: &FfmpegTools, dir: &std::path::Path) -> PathBuf {
    let path = dir.join("curved.mp4");
    make_video(
        tools,
        &path,
        W,
        H,
        30.0,
        3.0,
        18,
        &|t| Subject {
            centre: curved_centre(t),
            scale: 1.0,
            rotation_deg: 0.0,
            radius: 55.0,
        },
        &|_| (0.0, 0.0, None),
    );
    path
}

fn canvas(point: [f64; 2]) -> [f64; 2] {
    [point[0] - W as f64 / 2.0, point[1] - H as f64 / 2.0]
}

#[test]
fn tracking_follows_curved_path_forward_backward_both_and_cancel() {
    let Some(tools) = tools_or_skip() else { return };
    let dir = test_dir("curved");
    let path = curved_video(&tools, &dir);
    let project = Project::new("t", W as u32, H as u32, 30.0);
    let media = media_for(&path, W as u32, H as u32, 3.1);
    let clip = Clip::new_media(ClipId(2), MediaId(1), 0.0, 0.0, 3.0);
    let truth = |t: f64| canvas(curved_centre(t));
    let cancel = AtomicBool::new(false);

    // Forward from t=0.
    let req = TrackRequest::new(
        &tools,
        &project,
        &clip,
        &media,
        vec![truth(0.0)],
        80.0,
        48.0,
        0.0,
        TrackDirection::Forward,
    );
    let last_progress = std::cell::Cell::new(0.0);
    let samples = analyze_tracking(
        &req,
        &|p| {
            assert!((0.0..=1.0).contains(&p));
            assert!(p >= last_progress.get(), "progress must be monotonic");
            last_progress.set(p);
        },
        &cancel,
    )
    .unwrap();
    assert_eq!(last_progress.get(), 1.0);
    let (mean, max) = error_stats(&samples, &truth);
    let min_conf = samples.iter().map(|s| s.confidence).fold(1.0, f64::min);
    eprintln!(
        "curved forward: {} samples, mean err {mean:.3}px max {max:.3}px min conf {min_conf:.3}",
        samples.len()
    );
    assert_eq!(samples.len(), 91);
    assert!(mean < 1.5, "mean err {mean}");
    assert!(max < 4.0, "max err {max}");
    assert!(min_conf > 0.7, "min conf {min_conf}");
    assert_eq!(samples[0].confidence, 1.0);
    assert_eq!(samples[0].scale, 1.0);

    // Both directions from the middle.
    let req = TrackRequest::new(
        &tools,
        &project,
        &clip,
        &media,
        vec![truth(1.5)],
        80.0,
        48.0,
        1.5,
        TrackDirection::Both,
    );
    let samples = analyze_tracking(&req, &|_| {}, &cancel).unwrap();
    let (mean, max) = error_stats(&samples, &truth);
    eprintln!(
        "curved both: {} samples t {:.3}..{:.3}, mean err {mean:.3}px max {max:.3}px",
        samples.len(),
        samples.first().unwrap().t,
        samples.last().unwrap().t
    );
    assert_eq!(samples.len(), 91);
    assert!(samples.windows(2).all(|w| w[0].t < w[1].t));
    assert!(mean < 1.5, "mean err {mean}");
    assert!(max < 4.0, "max err {max}");

    // Backward from the end.
    let req = TrackRequest::new(
        &tools,
        &project,
        &clip,
        &media,
        vec![truth(3.0)],
        80.0,
        48.0,
        3.0,
        TrackDirection::Backward,
    );
    let samples = analyze_tracking(&req, &|_| {}, &cancel).unwrap();
    let (mean, max) = error_stats(&samples, &truth);
    eprintln!(
        "curved backward: {} samples, mean err {mean:.3}px max {max:.3}px",
        samples.len()
    );
    assert_eq!(samples.len(), 91);
    assert!(mean < 1.5, "mean err {mean}");
    assert!(max < 4.0, "max err {max}");

    // Cancellation via the progress callback.
    let cancel_flag = AtomicBool::new(false);
    let req = TrackRequest::new(
        &tools,
        &project,
        &clip,
        &media,
        vec![truth(0.0)],
        80.0,
        48.0,
        0.0,
        TrackDirection::Forward,
    );
    let result = analyze_tracking(
        &req,
        &|p| {
            if p > 0.3 {
                cancel_flag.store(true, Ordering::Relaxed);
            }
        },
        &cancel_flag,
    );
    assert!(matches!(result, Err(MediaError::Cancelled)), "{result:?}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn tracking_two_point_scale_and_rotation() {
    let Some(tools) = tools_or_skip() else { return };
    let dir = test_dir("twopoint");
    let path = dir.join("spin.mp4");
    // Centre drifts, subject grows 1.0 -> 1.6 and rotates
    // 0 -> 35 degrees clockwise over 3 s.
    let centre = |t: f64| {
        [
            320.0 + 40.0 * (t * 1.3).sin(),
            180.0 + 30.0 * (t * 0.9).cos() - 30.0,
        ]
    };
    let scale = |t: f64| 1.0 + 0.2 * t;
    let rotation = |t: f64| 35.0 * t / 3.0;
    make_video(
        &tools,
        &path,
        W,
        H,
        30.0,
        3.0,
        18,
        &|t| Subject {
            centre: centre(t),
            scale: scale(t),
            rotation_deg: rotation(t),
            radius: 55.0,
        },
        &|_| (0.0, 0.0, None),
    );
    let project = Project::new("t", W as u32, H as u32, 30.0);
    let media = media_for(&path, W as u32, H as u32, 3.1);
    let clip = Clip::new_media(ClipId(2), MediaId(1), 0.0, 0.0, 3.0);
    // Points at centre ± 45 px along the subject's x axis at t=0
    // (rotation 0 there, centre (320, 150)).
    let c0 = centre(0.0);
    let points = vec![canvas([c0[0] - 45.0, c0[1]]), canvas([c0[0] + 45.0, c0[1]])];
    let req = TrackRequest::new(
        &tools,
        &project,
        &clip,
        &media,
        points,
        64.0,
        40.0,
        0.0,
        TrackDirection::Forward,
    );
    let cancel = AtomicBool::new(false);
    let samples = analyze_tracking(&req, &|_| {}, &cancel).unwrap();
    let truth = |t: f64| canvas(centre(t));
    let (mean, max) = error_stats(&samples, &truth);
    let (mut scale_sum, mut scale_max) = (0.0, 0.0f64);
    let (mut rot_sum, mut rot_max) = (0.0, 0.0f64);
    for s in &samples {
        let se = (s.scale - scale(s.t)).abs();
        let re = (s.rotation_deg - rotation(s.t)).abs();
        scale_sum += se;
        scale_max = scale_max.max(se);
        rot_sum += re;
        rot_max = rot_max.max(re);
    }
    let n = samples.len() as f64;
    eprintln!(
        "two-point: {} samples, pos mean {mean:.3}px max {max:.3}px, \
         scale mean err {:.4} max {scale_max:.4} (final {:.3} vs {:.3}), \
         rotation mean err {:.3}deg max {rot_max:.3}deg (final {:.2} vs {:.2})",
        samples.len(),
        scale_sum / n,
        samples.last().unwrap().scale,
        scale(3.0),
        rot_sum / n,
        samples.last().unwrap().rotation_deg,
        rotation(3.0),
    );
    assert!(mean < 2.0, "pos mean err {mean}");
    assert!(max < 5.0, "pos max err {max}");
    assert!(scale_sum / n < 0.05, "scale mean err {}", scale_sum / n);
    assert!(scale_max < 0.12, "scale max err {scale_max}");
    assert!(rot_sum / n < 2.5, "rotation mean err {}", rot_sum / n);
    assert!(rot_max < 6.0, "rotation max err {rot_max}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn tracking_noise_compression_brightness_and_occlusion() {
    let Some(tools) = tools_or_skip() else { return };
    let dir = test_dir("occlusion");
    let path = dir.join("occlusion.mp4");
    // Subject crosses left->right behind a static occluder bar,
    // with sensor noise, a brightness ramp and heavy compression.
    let centre = |t: f64| [90.0 + 144.0 * t, 180.0 + 40.0 * (t * 2.0).sin()];
    make_video(
        &tools,
        &path,
        W,
        H,
        30.0,
        3.2,
        30,
        &|t| Subject {
            centre: centre(t),
            scale: 1.0,
            rotation_deg: 0.0,
            radius: 45.0,
        },
        &|t| (25.0 * t / 3.2, 14.0, Some((295.0, 425.0))),
    );
    let project = Project::new("t", W as u32, H as u32, 30.0);
    let media = media_for(&path, W as u32, H as u32, 3.3);
    let clip = Clip::new_media(ClipId(2), MediaId(1), 0.0, 0.0, 3.2);
    let truth = |t: f64| canvas(centre(t));
    let req = TrackRequest::new(
        &tools,
        &project,
        &clip,
        &media,
        vec![truth(0.0)],
        72.0,
        48.0,
        0.0,
        TrackDirection::Forward,
    );
    let cancel = AtomicBool::new(false);
    let samples = analyze_tracking(&req, &|_| {}, &cancel).unwrap();

    // Fully hidden while centre x in [340, 380] -> t in [1.74, 2.01].
    let hidden: Vec<&TrackingSample> = samples
        .iter()
        .filter(|s| (1.74..=2.01).contains(&s.t))
        .collect();
    let hidden_min_conf = hidden.iter().map(|s| s.confidence).fold(1.0, f64::min);
    let after: Vec<TrackingSample> = samples.iter().filter(|s| s.t >= 2.6).copied().collect();
    let (after_mean, after_max) = error_stats(&after, &truth);
    let after_min_conf = after.iter().map(|s| s.confidence).fold(1.0, f64::min);
    let visible: Vec<TrackingSample> = samples
        .iter()
        .filter(|s| s.t < 1.3 || s.t >= 2.6)
        .copied()
        .collect();
    let (visible_mean, visible_max) = error_stats(&visible, &truth);
    eprintln!(
        "occlusion/noise/crf30: {} samples, hidden min conf {hidden_min_conf:.3}, \
         after: mean err {after_mean:.3}px max {after_max:.3}px min conf {after_min_conf:.3}, \
         visible mean err {visible_mean:.3}px max {visible_max:.3}px",
        samples.len()
    );
    assert!(
        hidden_min_conf < 0.5,
        "confidence should drop while occluded, got {hidden_min_conf}"
    );
    assert!(after_mean < 3.0, "after-occlusion mean err {after_mean}");
    assert!(after_max < 6.0, "after-occlusion max err {after_max}");
    assert!(
        after_min_conf > 0.7,
        "confidence should recover, got {after_min_conf}"
    );
    assert!(visible_mean < 2.5, "visible mean err {visible_mean}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn tracking_speed_reverse_and_transformed_clip() {
    let Some(tools) = tools_or_skip() else { return };
    let dir = test_dir("speed");
    let path = dir.join("linear.mp4");
    // Subject moves right at 110 px/s in source time, 0..4 s.
    let centre_src = |t: f64| [80.0 + 110.0 * t, 180.0];
    make_video(
        &tools,
        &path,
        W,
        H,
        30.0,
        4.0,
        18,
        &|t| Subject {
            centre: centre_src(t),
            scale: 1.0,
            rotation_deg: 0.0,
            radius: 45.0,
        },
        &|_| (0.0, 0.0, None),
    );
    let project = Project::new("t", W as u32, H as u32, 30.0);
    let media = media_for(&path, W as u32, H as u32, 4.1);
    let cancel = AtomicBool::new(false);

    // 2x speed clip: timeline 0..2 s covers source 0..4 s.
    let mut clip = Clip::new_media(ClipId(2), MediaId(1), 0.0, 0.0, 2.0);
    clip.speed = 2.0;
    let truth = |t: f64| canvas(centre_src(2.0 * t));
    let req = TrackRequest::new(
        &tools,
        &project,
        &clip,
        &media,
        vec![truth(0.0)],
        72.0,
        56.0,
        0.0,
        TrackDirection::Forward,
    );
    let samples = analyze_tracking(&req, &|_| {}, &cancel).unwrap();
    let (mean, max) = error_stats(&samples, &truth);
    eprintln!(
        "speed 2x: {} samples, mean err {mean:.3}px max {max:.3}px",
        samples.len()
    );
    assert!(mean < 2.0 && max < 5.0, "mean {mean} max {max}");

    // Reverse clip: timeline 0..4 s plays source 4..0 s; the
    // subject moves left. Start point is where it appears at t=0.
    let mut clip = Clip::new_media(ClipId(2), MediaId(1), 0.0, 0.0, 4.0);
    clip.reverse = true;
    let truth = |t: f64| canvas(centre_src(4.0 - t));
    let req = TrackRequest::new(
        &tools,
        &project,
        &clip,
        &media,
        vec![truth(0.0)],
        72.0,
        48.0,
        0.0,
        TrackDirection::Forward,
    );
    let samples = analyze_tracking(&req, &|_| {}, &cancel).unwrap();
    let (mean, max) = error_stats(&samples, &truth);
    eprintln!(
        "reverse: {} samples, mean err {mean:.3}px max {max:.3}px",
        samples.len()
    );
    assert!(mean < 2.0 && max < 5.0, "mean {mean} max {max}");

    // Source clip itself transformed on the canvas (scaled 0.6,
    // offset, rotated 12°): points are picked and reported in
    // canvas space.
    let mut clip = Clip::new_media(ClipId(2), MediaId(1), 0.0, 0.0, 4.0);
    clip.transform = Transform {
        x: 60.0,
        y: -30.0,
        scale: 0.6,
        rotation_deg: 12.0,
        opacity: 1.0,
    };
    let transform = clip.transform;
    let truth = |t: f64| {
        source_point_to_canvas(
            centre_src(t),
            &transform,
            W as u32,
            H as u32,
            W as u32,
            H as u32,
        )
    };
    let req = TrackRequest::new(
        &tools,
        &project,
        &clip,
        &media,
        vec![truth(0.0)],
        56.0,
        40.0,
        0.0,
        TrackDirection::Forward,
    );
    let samples = analyze_tracking(&req, &|_| {}, &cancel).unwrap();
    let (mean, max) = error_stats(&samples, &truth);
    eprintln!(
        "transformed clip: {} samples, mean err {mean:.3}px max {max:.3}px",
        samples.len()
    );
    assert!(mean < 2.0 && max < 5.0, "mean {mean} max {max}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn tracking_apply_then_export_keeps_image_on_subject() {
    let Some(tools) = tools_or_skip() else { return };
    let dir = test_dir("apply");
    let path = curved_video(&tools, &dir);

    // Magenta square image to pin on the subject.
    let image_path = dir.join("marker.png");
    let status = tools
        .ffmpeg_command()
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=magenta:size=80x80",
        ])
        .args(["-frames:v", "1"])
        .arg(&image_path)
        .status()
        .unwrap();
    assert!(status.success());

    let mut editor = Editor::new(Project::new("apply-e2e", W as u32, H as u32, 30.0));
    let video_media = editor.add_media(
        path.to_string_lossy().into_owned(),
        MediaKind::Video,
        3.1,
        W as u32,
        H as u32,
        30.0,
        false,
    );
    let image_media = editor.add_media(
        image_path.to_string_lossy().into_owned(),
        MediaKind::Image,
        0.0,
        80,
        80,
        0.0,
        false,
    );
    let v1 = editor.project.tracks[0].id;
    let v2 = editor.project.tracks[1].id;
    let source_clip = editor
        .add_clip(
            v1,
            NewClip {
                media_id: video_media,
                timeline_start: 0.0,
                source_in: 0.0,
                duration: 3.0,
            },
        )
        .unwrap();
    let image_clip = editor
        .add_clip(
            v2,
            NewClip {
                media_id: image_media,
                timeline_start: 0.0,
                source_in: 0.0,
                duration: 3.0,
            },
        )
        .unwrap();
    // fit for 80x80 in 640x360 is 4.5; scale 0.18 -> ~65 px marker.
    editor.project.clip_mut(image_clip).unwrap().transform.scale = 0.18;

    // Analyse, store the track on the project, apply to the image.
    let truth = |t: f64| canvas(curved_centre(t));
    let (samples, track_id) = {
        let project = &editor.project;
        let clip = project.find_clip(source_clip).unwrap().1;
        let media = project.media(video_media).unwrap();
        let req = TrackRequest::new(
            &tools,
            project,
            clip,
            media,
            vec![truth(0.0)],
            80.0,
            48.0,
            0.0,
            TrackDirection::Forward,
        );
        let cancel = AtomicBool::new(false);
        let samples = analyze_tracking(&req, &|_| {}, &cancel).unwrap();
        (samples, editor.project.alloc_id())
    };
    editor.project.motion_tracks.push(MotionTrack {
        id: track_id,
        source_clip_id: source_clip,
        points: vec![truth(0.0)],
        template_size: 80.0,
        search_range: 48.0,
        start_time: 0.0,
        samples,
    });
    let report = {
        let track = editor.project.motion_track(track_id).unwrap().clone();
        let clip = editor.project.clip_mut(image_clip).unwrap();
        apply_motion_track(clip, &track, [0.0, 0.0], false, false)
    };
    eprintln!(
        "apply: {} samples in range, {} pos keyframes, replaced {}, max decimation err {:.3}px",
        report.samples_in_range,
        report.pos_keyframes,
        report.keyframes_replaced(),
        report.max_position_error_px
    );
    assert_eq!(report.samples_in_range, 91);
    assert!(report.pos_keyframes <= TRACKING_MAX_KEYFRAMES_PER_PROPERTY);
    assert!(report.max_position_error_px <= 1.0 + 1e-9);

    // Export through the normal path and measure the marker
    // centroid against the true subject centre.
    let out_path = dir.join("out.mp4");
    export_mp4(
        &tools,
        &editor.project,
        &out_path,
        &ExportOptions::default(),
        &mut |_| {},
    )
    .unwrap();
    for t in [0.5, 1.5, 2.5] {
        let frame = extract_frame(&tools, &out_path, t, W as u32, H as u32).unwrap();
        let (mut sx, mut sy, mut count) = (0.0f64, 0.0f64, 0usize);
        for y in 0..H {
            for x in 0..W {
                let i = (y * W + x) * 4;
                let (r, g, b) = (frame.rgba[i], frame.rgba[i + 1], frame.rgba[i + 2]);
                if r > 180 && g < 90 && b > 180 {
                    sx += x as f64;
                    sy += y as f64;
                    count += 1;
                }
            }
        }
        assert!(count > 500, "marker not found at t={t} ({count} px)");
        let centroid = [sx / count as f64, sy / count as f64];
        let expected = curved_centre(t);
        let dist = (centroid[0] - expected[0]).hypot(centroid[1] - expected[1]);
        eprintln!(
            "export t={t}: marker centroid ({:.1}, {:.1}) vs subject ({:.1}, {:.1}), dist {dist:.2}px",
            centroid[0], centroid[1], expected[0], expected[1]
        );
        assert!(dist < 4.0, "marker off subject by {dist}px at t={t}");
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn tracking_1080p_analysis_speed() {
    let Some(tools) = tools_or_skip() else { return };
    let dir = test_dir("1080p");
    let path = dir.join("big.mp4");
    let (bw, bh) = (1920usize, 1080usize);
    let centre = |t: f64| [420.0 + 270.0 * t, 540.0 + 160.0 * (t * 1.8).sin()];
    make_video(
        &tools,
        &path,
        bw,
        bh,
        30.0,
        4.0,
        20,
        &|t| Subject {
            centre: centre(t),
            scale: 1.0,
            rotation_deg: 0.0,
            radius: 110.0,
        },
        &|_| (0.0, 0.0, None),
    );
    let project = Project::new("t", bw as u32, bh as u32, 30.0);
    let media = media_for(&path, bw as u32, bh as u32, 4.1);
    let clip = Clip::new_media(ClipId(2), MediaId(1), 0.0, 0.0, 4.0);
    let truth = |t: f64| {
        let c = centre(t);
        [c[0] - bw as f64 / 2.0, c[1] - bh as f64 / 2.0]
    };
    let req = TrackRequest::new(
        &tools,
        &project,
        &clip,
        &media,
        vec![truth(0.0)],
        96.0,
        64.0,
        0.0,
        TrackDirection::Forward,
    );
    let cancel = AtomicBool::new(false);
    let started = std::time::Instant::now();
    let samples = analyze_tracking(&req, &|_| {}, &cancel).unwrap();
    let elapsed = started.elapsed().as_secs_f64();
    let (mean, max) = error_stats(&samples, &truth);
    let (aw, ah) = analysis_size(bw as u32, bh as u32, DEFAULT_ANALYSIS_LONG_EDGE);
    eprintln!(
        "1080p: {} frames analysed at {aw}x{ah} in {elapsed:.2}s = {:.1} analysis fps, \
         mean err {mean:.3}px max {max:.3}px (canvas px)",
        samples.len(),
        samples.len() as f64 / elapsed
    );
    assert_eq!(samples.len(), 121);
    assert!(mean < 3.0, "mean err {mean}");
    assert!(max < 8.0, "max err {max}");

    std::fs::remove_dir_all(&dir).ok();
}

/// Regression: a clip that runs to the very end of its media has
/// no source frame at the clip end (the last frame is one frame
/// earlier). Analysis must succeed with samples up to that frame
/// instead of failing on the missing tail frame — this is the
/// common case of a clip appended at full media length.
#[test]
fn tracking_clip_ending_at_media_end() {
    let Some(tools) = tools_or_skip() else { return };
    let dir = test_dir("media-end");
    let path = dir.join("media-end.mp4");
    // Exactly 90 frames at 30fps (t = 0 .. 2.967), so the file
    // duration is 3.0s with no frame at t = 3.0.
    let base = background(W, H);
    let frames: Vec<Vec<u8>> = (0..90)
        .map(|i| {
            let t = i as f64 / 30.0;
            render(
                &base,
                W,
                H,
                Subject {
                    centre: curved_centre(t),
                    scale: 1.0,
                    rotation_deg: 0.0,
                    radius: 55.0,
                },
                0.0,
                0.0,
                i,
                None,
            )
        })
        .collect();
    encode(&tools, &path, W, H, 30.0, 18, &frames);
    let project = Project::new("t", W as u32, H as u32, 30.0);
    let media = media_for(&path, W as u32, H as u32, 3.0);
    let clip = Clip::new_media(ClipId(2), MediaId(1), 0.0, 0.0, 3.0);
    let truth = |t: f64| canvas(curved_centre(t));
    let cancel = AtomicBool::new(false);
    for direction in [TrackDirection::Forward, TrackDirection::Both] {
        let req = TrackRequest::new(
            &tools,
            &project,
            &clip,
            &media,
            vec![truth(0.0)],
            80.0,
            48.0,
            0.0,
            direction,
        );
        let samples = analyze_tracking(&req, &|_| {}, &cancel)
            .expect("analysis to the media end must not fail on the tail frame");
        assert_eq!(samples.len(), 90, "{direction:?}");
        assert!(
            (samples.last().unwrap().t - 89.0 / 30.0).abs() < 1e-9,
            "{direction:?} last t {}",
            samples.last().unwrap().t
        );
        let (mean, max) = error_stats(&samples, &truth);
        assert!(
            mean < 3.0 && max < 8.0,
            "{direction:?} mean {mean} max {max}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}
