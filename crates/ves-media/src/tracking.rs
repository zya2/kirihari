//! Motion tracking: follow one or two points through a video clip
//! and report where they go, so another clip (image, telop, …) can
//! be keyframed to follow the subject.
//!
//! Pure Rust + one ffmpeg child process (through
//! [`FfmpegTools::ffmpeg_command`], so no console window flashes):
//! the clip's source span is streamed as downscaled grayscale
//! rawvideo and each point is followed with normalised
//! cross-correlation (NCC) template matching.
//!
//! # How it works
//!
//! - Analysis runs in *source* pixel space at a reduced resolution
//!   (long edge capped at [`DEFAULT_ANALYSIS_LONG_EDGE`]). The
//!   user's canvas-space points are converted to source space with
//!   the source clip's transform at the start time; every sample is
//!   converted back to canvas space with the transform at that
//!   sample's time. A source clip that is itself scaled / rotated /
//!   keyframed on the canvas therefore still tracks correctly.
//!   Crop and flip effects are *not* modelled (see limitations).
//! - Each point carries two templates: the fixed *anchor* template
//!   from the start frame and a slowly adapting template (updated
//!   with a small alpha only on high-confidence matches). The match
//!   score is the mean of the two NCC scores. The anchor prevents
//!   long-term drift; the adaptive template follows gradual
//!   appearance change (scale, rotation, lighting). A purely
//!   adaptive template drifts; a purely fixed one loses a subject
//!   that turns or grows — the blend is the compromise.
//! - Search is centred on a constant-velocity prediction from the
//!   previous two positions, within `search_range`. A coarse
//!   (stride-2) pass followed by a full-resolution refinement keeps
//!   the cost bounded for large templates/search windows; the peak
//!   is refined to sub-pixel accuracy by parabolic interpolation.
//! - When the best score falls below [`LOST_SCORE_THRESHOLD`] the
//!   frame is reported at the velocity prediction with the low
//!   score as its confidence (the failure is visible in the data,
//!   not hidden), the template is not updated, and the search
//!   radius grows (up to 3×) until the subject is re-acquired.
//! - Two-point mode tracks both points independently and derives
//!   midpoint / relative scale / relative rotation with
//!   [`ves_core::two_point_transform`]; confidence is the lower of
//!   the two. The pair's scale/rotation estimate also warps each
//!   point's templates before searching (and unwarps the adaptive
//!   update), so a subject that grows or turns stays matchable
//!   with axis-aligned patches.
//!
//! # Limitations
//!
//! - Constant clip speed only: freeze frames and speed ramps
//!   (speed keyframes) are rejected with an explanatory error.
//!   Reverse playback and constant speed ≠ 1 are supported.
//! - Crop / flip effects on the source clip are ignored: points
//!   are mapped as if the full source frame were placed on the
//!   canvas. Tracking a cropped/flipped clip gives offset results.
//! - The template is a fixed-size axis-aligned patch. In
//!   two-point mode the templates are warped by the estimated
//!   scale/rotation, which keeps large turns/growth trackable;
//!   in one-point mode there is no such estimate, so large
//!   rotation (>~30°) or scale change (>~2×) of the subject
//!   degrades the match even with the adaptive template.
//! - Featureless (flat) template areas cannot be tracked; analysis
//!   refuses to start when the template has almost no contrast.
//! - Fast motion beyond `search_range` per frame, and occlusion
//!   longer than the velocity prediction stays valid, lose the
//!   subject (confidence shows it; re-acquisition is attempted
//!   with a widened search).
//! - Samples are taken at the project frame rate; the first sample
//!   is exactly at `start_time`, the last is the final frame time
//!   inside the clip (not necessarily the clip end).

use crate::tools::FfmpegTools;
use crate::MediaError;
use std::io::Read;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use ves_core::{two_point_transform, Clip, Media, MediaKind, Project, TrackingSample, Transform};

/// Default cap on the analysis resolution's long edge, in pixels.
/// 960 keeps a 1080p source at half scale: sub-pixel refinement
/// still resolves ~0.2 canvas px, while the NCC search (whose cost
/// grows with the fourth power of the scale factor: template area ×
/// search area) stays fast. Sources smaller than the cap are
/// analysed at native resolution.
pub const DEFAULT_ANALYSIS_LONG_EDGE: u32 = 960;

/// Match score below which a frame counts as lost: the position is
/// the velocity prediction and the (low) score is recorded as the
/// confidence.
pub const LOST_SCORE_THRESHOLD: f64 = 0.5;

/// Score at or above which the adaptive template is slowly updated
/// towards the matched patch.
const TEMPLATE_UPDATE_MIN_SCORE: f64 = 0.85;
/// Adaptive-template learning rate per frame.
const TEMPLATE_UPDATE_ALPHA: f32 = 0.05;
/// Minimum template contrast (gray-level standard deviation) to
/// start tracking; below this the patch is effectively flat.
const MIN_TEMPLATE_STDDEV: f64 = 3.0;

/// Which way to analyse from `start_time`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackDirection {
    /// From `start_time` to the clip end.
    Forward,
    /// From `start_time` back to the clip start.
    Backward,
    /// Both ways, merged into one time-sorted sample list.
    Both,
}

/// Everything [`analyze_tracking`] needs. Build it directly or with
/// [`TrackRequest::new`] (which fills the project geometry from a
/// [`Project`] and the analysis resolution with the default).
pub struct TrackRequest<'a> {
    pub tools: &'a FfmpegTools,
    /// Project canvas size, pixels.
    pub project_width: u32,
    pub project_height: u32,
    /// Project frame rate; samples are taken at this rate.
    pub project_fps: f64,
    /// The clip whose picture is analysed. Must be a media clip
    /// referencing `media`.
    pub clip: &'a Clip,
    /// The clip's media. `media.path` is decoded as-is (the
    /// original file, never a proxy — pass a substituted `Media`
    /// if a proxy is really wanted).
    pub media: &'a Media,
    /// One point (position only) or two points (position + scale +
    /// rotation), in canvas-centre-origin project pixels at
    /// `start_time` — the same coordinates as `Transform::x/y`.
    pub points: Vec<[f64; 2]>,
    /// Template patch side length, canvas pixels. Converted to
    /// analysis pixels internally and clamped to 11..=201 there.
    pub template_size: f64,
    /// Per-frame search radius around the predicted position,
    /// canvas pixels. Must cover the subject's per-frame movement
    /// (plus prediction error); larger is slower and more prone to
    /// false matches.
    pub search_range: f64,
    /// Timeline time the points were picked at; must lie inside
    /// the clip. Scale/rotation in the result are relative to this
    /// time (1.0 / 0.0 there).
    pub start_time: f64,
    pub direction: TrackDirection,
    /// Cap on the analysis resolution's long edge (see
    /// [`DEFAULT_ANALYSIS_LONG_EDGE`]).
    pub analysis_long_edge: u32,
}

impl<'a> TrackRequest<'a> {
    /// A request with the project geometry taken from `project` and
    /// the default analysis resolution.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tools: &'a FfmpegTools,
        project: &Project,
        clip: &'a Clip,
        media: &'a Media,
        points: Vec<[f64; 2]>,
        template_size: f64,
        search_range: f64,
        start_time: f64,
        direction: TrackDirection,
    ) -> Self {
        TrackRequest {
            tools,
            project_width: project.width,
            project_height: project.height,
            project_fps: project.fps,
            clip,
            media,
            points,
            template_size,
            search_range,
            start_time,
            direction,
            analysis_long_edge: DEFAULT_ANALYSIS_LONG_EDGE,
        }
    }
}

/// Fit-to-canvas scale of a media frame: the factor the render
/// graph applies before `Transform::scale`
/// (`min(pw/sw, ph/sh)`, picture centred on the canvas).
pub fn fit_scale(
    project_width: u32,
    project_height: u32,
    media_width: u32,
    media_height: u32,
) -> f64 {
    if media_width == 0 || media_height == 0 {
        return 1.0;
    }
    (project_width as f64 / media_width as f64).min(project_height as f64 / media_height as f64)
}

/// Converts a canvas-space point (centre origin, project pixels)
/// to source-frame pixels (top-left origin), given the clip's
/// transform at that moment. Inverse of
/// [`source_point_to_canvas`]. Crop/flip effects are not modelled.
pub fn canvas_point_to_source(
    point: [f64; 2],
    transform: &Transform,
    project_width: u32,
    project_height: u32,
    media_width: u32,
    media_height: u32,
) -> [f64; 2] {
    let total =
        fit_scale(project_width, project_height, media_width, media_height) * transform.scale;
    let total = if total.abs() > 1e-9 { total } else { 1e-9 };
    // Undo translation, then rotation (clockwise on screen, y
    // down), then scale; the source centre sits at the canvas
    // centre plus the transform offset.
    let dx = point[0] - transform.x;
    let dy = point[1] - transform.y;
    let rad = transform.rotation_deg.to_radians();
    let (sin, cos) = rad.sin_cos();
    let ux = (dx * cos + dy * sin) / total;
    let uy = (-dx * sin + dy * cos) / total;
    [
        ux + media_width as f64 / 2.0,
        uy + media_height as f64 / 2.0,
    ]
}

/// Converts a source-frame point (top-left origin, source pixels)
/// to canvas space (centre origin, project pixels), given the
/// clip's transform at that moment. Inverse of
/// [`canvas_point_to_source`].
pub fn source_point_to_canvas(
    point: [f64; 2],
    transform: &Transform,
    project_width: u32,
    project_height: u32,
    media_width: u32,
    media_height: u32,
) -> [f64; 2] {
    let total =
        fit_scale(project_width, project_height, media_width, media_height) * transform.scale;
    let ux = (point[0] - media_width as f64 / 2.0) * total;
    let uy = (point[1] - media_height as f64 / 2.0) * total;
    let rad = transform.rotation_deg.to_radians();
    let (sin, cos) = rad.sin_cos();
    [
        ux * cos - uy * sin + transform.x,
        ux * sin + uy * cos + transform.y,
    ]
}

/// Analysis resolution for a source frame: native size unless the
/// long edge exceeds `long_edge_cap`, in which case it is scaled
/// down proportionally (never below 16 px per side).
pub fn analysis_size(media_width: u32, media_height: u32, long_edge_cap: u32) -> (u32, u32) {
    let long = media_width.max(media_height);
    if long == 0 || long_edge_cap == 0 || long <= long_edge_cap {
        return (media_width.max(1), media_height.max(1));
    }
    let k = long_edge_cap as f64 / long as f64;
    (
        ((media_width as f64 * k).round() as u32).max(16),
        ((media_height as f64 * k).round() as u32).max(16),
    )
}

// ---------------------------------------------------------------------
// Grayscale frame + integral images
// ---------------------------------------------------------------------

struct GrayFrame {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

/// Summed-area tables of pixel values and squared values, for O(1)
/// patch mean/variance during NCC.
struct Integral {
    /// `(width + 1) × (height + 1)`, row-major.
    sum: Vec<f64>,
    sum_sq: Vec<f64>,
    stride: usize,
}

impl Integral {
    fn build(frame: &GrayFrame) -> Integral {
        let stride = frame.width + 1;
        let mut sum = vec![0.0; stride * (frame.height + 1)];
        let mut sum_sq = vec![0.0; stride * (frame.height + 1)];
        for y in 0..frame.height {
            let mut row_sum = 0.0;
            let mut row_sq = 0.0;
            for x in 0..frame.width {
                let v = frame.data[y * frame.width + x] as f64;
                row_sum += v;
                row_sq += v * v;
                sum[(y + 1) * stride + x + 1] = sum[y * stride + x + 1] + row_sum;
                sum_sq[(y + 1) * stride + x + 1] = sum_sq[y * stride + x + 1] + row_sq;
            }
        }
        Integral {
            sum,
            sum_sq,
            stride,
        }
    }

    /// `(sum, sum of squares)` over `[x, x+w) × [y, y+h)`.
    fn patch(&self, x: usize, y: usize, w: usize, h: usize) -> (f64, f64) {
        let s = self.stride;
        let rect = |table: &Vec<f64>| {
            table[(y + h) * s + x + w] - table[y * s + x + w] - table[(y + h) * s + x]
                + table[y * s + x]
        };
        (rect(&self.sum), rect(&self.sum_sq))
    }
}

// ---------------------------------------------------------------------
// Template + NCC search
// ---------------------------------------------------------------------

/// A square template patch. `centre_offset` is the tracked point's
/// position relative to the patch's top-left corner, so a match at
/// origin `(ox, oy)` puts the point at `origin + centre_offset`.
#[derive(Clone)]
struct Template {
    size: usize,
    px: Vec<f32>,
    mean: f32,
    /// `sqrt(Σ (p - mean)²)`; near zero for a flat patch.
    norm: f32,
    centre_offset: [f64; 2],
}

impl Template {
    fn from_patch(size: usize, px: Vec<f32>, centre_offset: [f64; 2]) -> Template {
        let mut template = Template {
            size,
            px,
            mean: 0.0,
            norm: 0.0,
            centre_offset,
        };
        template.recompute_stats();
        template
    }

    fn recompute_stats(&mut self) {
        let n = self.px.len() as f32;
        self.mean = self.px.iter().sum::<f32>() / n;
        self.norm = self
            .px
            .iter()
            .map(|p| (p - self.mean) * (p - self.mean))
            .sum::<f32>()
            .sqrt();
    }

    /// Gray-level standard deviation of the patch.
    fn stddev(&self) -> f64 {
        self.norm as f64 / (self.px.len() as f64).sqrt()
    }

    /// Extracts the patch whose top-left corner is `(ox, oy)`.
    /// The caller guarantees the patch lies inside the frame.
    fn extract(
        frame: &GrayFrame,
        ox: usize,
        oy: usize,
        size: usize,
        centre_offset: [f64; 2],
    ) -> Template {
        let mut px = Vec::with_capacity(size * size);
        for y in oy..oy + size {
            let row = &frame.data[y * frame.width + ox..y * frame.width + ox + size];
            px.extend(row.iter().map(|&v| v as f32));
        }
        Template::from_patch(size, px, centre_offset)
    }

    /// This template resampled as it will appear when the subject
    /// has scaled by `scale_rel` and rotated by `rotation_deg`
    /// (clockwise) relative to when the template was taken. Used
    /// in two-point mode, where the pair transform estimates the
    /// subject's scale/rotation: searching with the warped
    /// template keeps the axis-aligned NCC valid for a turning /
    /// growing subject. Pixels that map outside the original
    /// template are filled with the template mean (neutral for
    /// NCC).
    fn warped(&self, scale_rel: f64, rotation_deg: f64) -> Template {
        let rad = rotation_deg.to_radians();
        let (sin, cos) = rad.sin_cos();
        let scale = scale_rel.max(1e-6);
        let mut px = vec![self.mean; self.size * self.size];
        for ty in 0..self.size {
            for tx in 0..self.size {
                // Offset in the warped (current-appearance) patch
                // -> offset in the original template.
                let ux = tx as f64 - self.centre_offset[0];
                let uy = ty as f64 - self.centre_offset[1];
                let ox = (ux * cos + uy * sin) / scale + self.centre_offset[0];
                let oy = (-ux * sin + uy * cos) / scale + self.centre_offset[1];
                if let Some(v) = sample_bilinear(&self.px, self.size, self.size, ox, oy) {
                    px[ty * self.size + tx] = v;
                }
            }
        }
        Template::from_patch(self.size, px, self.centre_offset)
    }
}

/// Bilinear sample of a float image at `(x, y)`; `None` outside.
fn sample_bilinear(px: &[f32], width: usize, height: usize, x: f64, y: f64) -> Option<f32> {
    if x < 0.0 || y < 0.0 || x > (width - 1) as f64 || y > (height - 1) as f64 {
        return None;
    }
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let fx = (x - x0 as f64) as f32;
    let fy = (y - y0 as f64) as f32;
    let v = px[y0 * width + x0] * (1.0 - fx) * (1.0 - fy)
        + px[y0 * width + x1] * fx * (1.0 - fy)
        + px[y1 * width + x0] * (1.0 - fx) * fy
        + px[y1 * width + x1] * fx * fy;
    Some(v)
}

/// Bilinear sample of a gray frame at `(x, y)`; `None` outside.
fn sample_frame(frame: &GrayFrame, x: f64, y: f64) -> Option<f32> {
    if x < 0.0 || y < 0.0 || x > (frame.width - 1) as f64 || y > (frame.height - 1) as f64 {
        return None;
    }
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(frame.width - 1);
    let y1 = (y0 + 1).min(frame.height - 1);
    let fx = (x - x0 as f64) as f32;
    let fy = (y - y0 as f64) as f32;
    let at = |xx: usize, yy: usize| frame.data[yy * frame.width + xx] as f32;
    Some(
        at(x0, y0) * (1.0 - fx) * (1.0 - fy)
            + at(x1, y0) * fx * (1.0 - fy)
            + at(x0, y1) * (1.0 - fx) * fy
            + at(x1, y1) * fx * fy,
    )
}

/// A template subsampled by `stride` for the coarse search stages,
/// with its own mean/norm over the subsampled pixels.
struct SubTemplate {
    /// Subsampled side length.
    size: usize,
    stride: usize,
    px: Vec<f32>,
    mean: f32,
    norm: f32,
}

impl SubTemplate {
    fn of(template: &Template, stride: usize) -> SubTemplate {
        if stride <= 1 {
            return SubTemplate {
                size: template.size,
                stride: 1,
                px: template.px.clone(),
                mean: template.mean,
                norm: template.norm,
            };
        }
        let size = template.size.div_ceil(stride);
        let mut px = Vec::with_capacity(size * size);
        for sy in 0..size {
            for sx in 0..size {
                px.push(template.px[(sy * stride) * template.size + sx * stride]);
            }
        }
        let n = px.len() as f32;
        let mean = px.iter().sum::<f32>() / n;
        let norm = px
            .iter()
            .map(|p| (p - mean) * (p - mean))
            .sum::<f32>()
            .sqrt();
        SubTemplate {
            size,
            stride,
            px,
            mean,
            norm,
        }
    }
}

/// NCC of one template against the patch at origin `(ox, oy)`,
/// given the patch's precomputed sum / sum-of-squares and the
/// cross term `Σ template·patch` over the (sub)sampled pixels.
///
/// For stride > 1 the patch statistics cover the full patch while
/// the cross term covers the subsample; the patch norm is scaled
/// by the subsample fraction, which makes the score a close
/// approximation — good enough to rank coarse candidates, and the
/// final stride-1 stage is exact.
fn ncc_score(
    template: &SubTemplate,
    cross: f32,
    patch_sum: f64,
    patch_sq: f64,
    full_patch_px: usize,
) -> f32 {
    let n_sub = template.px.len() as f64;
    let patch_mean = patch_sum / full_patch_px as f64;
    let patch_var_sum = (patch_sq - full_patch_px as f64 * patch_mean * patch_mean).max(0.0);
    // Σ(p - mean)² over the subsample ≈ full sum × (n_sub / n_full).
    let patch_norm = (patch_var_sum * n_sub / full_patch_px as f64).sqrt();
    let denom = template.norm as f64 * patch_norm;
    if denom <= 1e-6 {
        return 0.0;
    }
    let numer = cross as f64 - n_sub * template.mean as f64 * patch_mean;
    (numer / denom).clamp(-1.0, 1.0) as f32
}

/// Cross term `Σ template·patch` for a (sub)template at `(ox, oy)`.
fn cross_term(frame: &GrayFrame, template: &SubTemplate, ox: usize, oy: usize) -> f32 {
    let mut acc = 0.0f32;
    if template.stride == 1 {
        for ty in 0..template.size {
            let frame_row = &frame.data
                [(oy + ty) * frame.width + ox..(oy + ty) * frame.width + ox + template.size];
            let tmpl_row = &template.px[ty * template.size..(ty + 1) * template.size];
            for (t, p) in tmpl_row.iter().zip(frame_row.iter()) {
                acc += t * *p as f32;
            }
        }
    } else {
        for ty in 0..template.size {
            let fy = oy + ty * template.stride;
            let tmpl_row = &template.px[ty * template.size..(ty + 1) * template.size];
            for (tx, t) in tmpl_row.iter().enumerate() {
                acc += t * frame.data[fy * frame.width + ox + tx * template.stride] as f32;
            }
        }
    }
    acc
}

struct SearchHit {
    /// Matched point position (frame pixels, sub-pixel refined).
    point: [f64; 2],
    /// Blended NCC score at the peak, -1..=1.
    score: f64,
}

/// `(best_origin_x, best_origin_y, best_score, score_grid)` where
/// the grid is `(scores, grid_w, grid_h, lo_x, lo_y)` for stride 1.
type SearchStageResult = Option<(
    usize,
    usize,
    f32,
    Option<(Vec<f32>, usize, usize, usize, usize)>,
)>;

/// One search stage: evaluates the blended (anchor + adaptive) NCC
/// at candidate origins on a `stride` grid within `radius` of the
/// predicted point. Returns the best origin, its score, and (for
/// stride 1) the score grid for sub-pixel refinement.
#[allow(clippy::too_many_arguments)]
fn search_stage(
    frame: &GrayFrame,
    integral: &Integral,
    anchor: &SubTemplate,
    adaptive: &SubTemplate,
    template_size: usize,
    centre_offset: [f64; 2],
    predicted: [f64; 2],
    radius: f64,
    stride: usize,
) -> SearchStageResult {
    if frame.width < template_size || frame.height < template_size {
        return None;
    }
    let max_ox = frame.width - template_size;
    let max_oy = frame.height - template_size;
    // Candidate origins whose resulting point lies within radius
    // of the prediction (per axis; a square window).
    let lo_x = (predicted[0] - radius - centre_offset[0]).ceil() as i64;
    let hi_x = (predicted[0] + radius - centre_offset[0]).floor() as i64;
    let lo_y = (predicted[1] - radius - centre_offset[1]).ceil() as i64;
    let hi_y = (predicted[1] + radius - centre_offset[1]).floor() as i64;
    let lo_x = lo_x.clamp(0, max_ox as i64) as usize;
    let hi_x = hi_x.clamp(0, max_ox as i64) as usize;
    let lo_y = lo_y.clamp(0, max_oy as i64) as usize;
    let hi_y = hi_y.clamp(0, max_oy as i64) as usize;
    if lo_x > hi_x || lo_y > hi_y {
        return None;
    }
    let full_patch_px = template_size * template_size;
    let grid_w = (hi_x - lo_x) / stride + 1;
    let grid_h = (hi_y - lo_y) / stride + 1;
    let mut grid = if stride == 1 {
        Some(vec![f32::NEG_INFINITY; grid_w * grid_h])
    } else {
        None
    };

    // Candidate rows are independent: split them across threads
    // when the stage is big enough to be worth it. The merge is
    // deterministic (highest score, then smallest oy, then
    // smallest ox), so results do not depend on thread count.
    let rows: Vec<usize> = (0..grid_h).map(|r| lo_y + r * stride).collect();
    let work = grid_w * grid_h * anchor.px.len() * 2;
    let threads = if work > 1_000_000 && grid_h >= 8 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(8)
            .min(grid_h)
    } else {
        1
    };

    // Processes candidate rows `rows[range]`, writing stride-1
    // scores into `grid_rows` (the matching slice of the grid).
    let process = |row_range: std::ops::Range<usize>,
                   grid_rows: Option<&mut [f32]>|
     -> Option<(usize, usize, f32)> {
        let mut grid_rows = grid_rows;
        let mut best: Option<(usize, usize, f32)> = None;
        for (local_row, &oy) in rows[row_range.clone()].iter().enumerate() {
            let mut ox = lo_x;
            while ox <= hi_x {
                let (patch_sum, patch_sq) = integral.patch(ox, oy, template_size, template_size);
                let score_anchor = ncc_score(
                    anchor,
                    cross_term(frame, anchor, ox, oy),
                    patch_sum,
                    patch_sq,
                    full_patch_px,
                );
                let score_adaptive = ncc_score(
                    adaptive,
                    cross_term(frame, adaptive, ox, oy),
                    patch_sum,
                    patch_sq,
                    full_patch_px,
                );
                let score = 0.5 * (score_anchor + score_adaptive);
                if let Some(grid_rows) = grid_rows.as_deref_mut() {
                    grid_rows[local_row * grid_w + (ox - lo_x) / stride] = score;
                }
                let better = match best {
                    None => true,
                    Some((bx, by, bs)) => {
                        score > bs || (score == bs && (oy < by || (oy == by && ox < bx)))
                    }
                };
                if better {
                    best = Some((ox, oy, score));
                }
                ox += stride;
            }
        }
        best
    };

    let best = if threads <= 1 {
        process(0..grid_h, grid.as_deref_mut())
    } else {
        let chunk = grid_h.div_ceil(threads);
        let mut grid_chunks: Vec<Option<&mut [f32]>> = match grid.as_deref_mut() {
            Some(grid) => grid.chunks_mut(chunk * grid_w).map(Some).collect(),
            None => (0..threads).map(|_| None).collect(),
        };
        let partials: Vec<Option<(usize, usize, f32)>> = std::thread::scope(|scope| {
            let handles: Vec<_> = grid_chunks
                .drain(..)
                .enumerate()
                .map(|(i, grid_chunk)| {
                    let start = i * chunk;
                    let end = (start + chunk).min(grid_h);
                    let process = &process;
                    scope.spawn(move || {
                        if start >= end {
                            None
                        } else {
                            process(start..end, grid_chunk)
                        }
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or(None))
                .collect()
        });
        partials
            .into_iter()
            .flatten()
            .fold(None::<(usize, usize, f32)>, |best, cand| match best {
                None => Some(cand),
                Some((bx, by, bs)) => {
                    if cand.2 > bs
                        || (cand.2 == bs && (cand.1 < by || (cand.1 == by && cand.0 < bx)))
                    {
                        Some(cand)
                    } else {
                        Some((bx, by, bs))
                    }
                }
            })
    };

    best.map(|(ox, oy, score)| (ox, oy, score, grid.map(|g| (g, grid_w, grid_h, lo_x, lo_y))))
}

/// Parabolic peak offset from three samples `(-1, a), (0, b),
/// (1, c)`; 0 when the parabola is degenerate or convex.
fn parabola_offset(a: f32, b: f32, c: f32) -> f64 {
    let denom = a - 2.0 * b + c;
    if denom >= -1e-9 {
        return 0.0;
    }
    (0.5 * (a - c) / denom).clamp(-1.0, 1.0) as f64
}

/// Searches for the templates around `predicted` within `radius`
/// (frame pixels): coarse stride stages first when the template /
/// window are large, always ending with an exact stride-1 stage
/// and parabolic sub-pixel refinement.
fn search(
    frame: &GrayFrame,
    integral: &Integral,
    anchor: &Template,
    adaptive: &Template,
    predicted: [f64; 2],
    radius: f64,
) -> Option<SearchHit> {
    let template_size = anchor.size;
    let centre_offset = anchor.centre_offset;
    // Stage plan by rough cost (candidates × template pixels):
    // stride 2 quarters both, stride 4 divides by 256. The final
    // stage always runs at stride 1 in a small window.
    let candidates = (2.0 * radius + 1.0).powi(2);
    let cost = candidates * (template_size * template_size) as f64;
    let strides: &[usize] = if cost > 24.0e6 {
        &[4, 2, 1]
    } else if cost > 1.5e6 {
        &[2, 1]
    } else {
        &[1]
    };

    let mut centre = predicted;
    let mut stage_radius = radius;
    let mut hit: Option<SearchHit> = None;
    for (stage, &stride) in strides.iter().enumerate() {
        let sub_anchor = SubTemplate::of(anchor, stride);
        let sub_adaptive = SubTemplate::of(adaptive, stride);
        let (ox, oy, score, grid) = search_stage(
            frame,
            integral,
            &sub_anchor,
            &sub_adaptive,
            template_size,
            centre_offset,
            centre,
            stage_radius,
            stride,
        )?;
        let mut point = [ox as f64 + centre_offset[0], oy as f64 + centre_offset[1]];
        if stride == 1 {
            // Sub-pixel refinement from the score grid neighbours.
            if let Some((grid, grid_w, grid_h, lo_x, lo_y)) = grid {
                let gx = ox - lo_x;
                let gy = oy - lo_y;
                if gx > 0 && gx + 1 < grid_w {
                    point[0] += parabola_offset(
                        grid[gy * grid_w + gx - 1],
                        grid[gy * grid_w + gx],
                        grid[gy * grid_w + gx + 1],
                    );
                }
                if gy > 0 && gy + 1 < grid_h {
                    point[1] += parabola_offset(
                        grid[(gy - 1) * grid_w + gx],
                        grid[gy * grid_w + gx],
                        grid[(gy + 1) * grid_w + gx],
                    );
                }
            }
        }
        hit = Some(SearchHit {
            point,
            score: score as f64,
        });
        centre = point;
        // Next stage only needs to cover the coarse grid spacing
        // (plus a pixel of slack for the approximate coarse score).
        stage_radius = (stride as f64) + 1.0;
        let _ = stage;
    }
    hit
}

// ---------------------------------------------------------------------
// Per-point tracker state
// ---------------------------------------------------------------------

struct PointTracker {
    anchor: Template,
    adaptive: Template,
    /// Last reported position (analysis pixels).
    pos: [f64; 2],
    /// Per-frame velocity estimate (analysis pixels / frame).
    velocity: [f64; 2],
    /// Consecutive lost frames (widens the search).
    lost_frames: u32,
    search_radius: f64,
}

impl PointTracker {
    /// Creates a tracker at `point` (analysis pixels) from the
    /// start frame. Errors when the template patch is effectively
    /// flat.
    fn new(
        frame: &GrayFrame,
        point: [f64; 2],
        template_size: usize,
        search_radius: f64,
        point_index: usize,
    ) -> Result<PointTracker, MediaError> {
        if frame.width < template_size || frame.height < template_size {
            return Err(MediaError::TrackingFailed(
                "映像が小さすぎて追跡できません".into(),
            ));
        }
        let max_ox = (frame.width - template_size) as i64;
        let max_oy = (frame.height - template_size) as i64;
        let ox = ((point[0] - (template_size as f64 - 1.0) / 2.0).round() as i64).clamp(0, max_ox);
        let oy = ((point[1] - (template_size as f64 - 1.0) / 2.0).round() as i64).clamp(0, max_oy);
        let centre_offset = [point[0] - ox as f64, point[1] - oy as f64];
        let template = Template::extract(
            frame,
            ox as usize,
            oy as usize,
            template_size,
            centre_offset,
        );
        if template.stddev() < MIN_TEMPLATE_STDDEV {
            return Err(MediaError::TrackingFailed(format!(
                "追跡点{}の周囲が無地に近く、追跡できません。模様や輪郭のある場所を選んでください",
                point_index + 1
            )));
        }
        Ok(PointTracker {
            adaptive: template.clone(),
            anchor: template,
            pos: point,
            velocity: [0.0, 0.0],
            lost_frames: 0,
            search_radius,
        })
    }

    /// Advances one frame. Returns `(position, confidence)` in
    /// analysis pixels / 0..=1. On a lost frame the position is
    /// the velocity prediction and the confidence is the low match
    /// score.
    /// `warp` is the subject's estimated `(scale, rotation_deg)`
    /// relative to the start frame (two-point mode only); the
    /// templates are warped by it before searching and the
    /// adaptive update is unwarped, so both templates stay in
    /// start-frame appearance space.
    fn step(
        &mut self,
        frame: &GrayFrame,
        integral: &Integral,
        warp: Option<(f64, f64)>,
    ) -> ([f64; 2], f64) {
        let predicted = [
            self.pos[0] + self.velocity[0],
            self.pos[1] + self.velocity[1],
        ];
        let radius = self.search_radius * (1.0 + 0.5 * self.lost_frames as f64).min(3.0);
        let warped;
        let (anchor, adaptive) = match warp {
            Some((scale, rotation)) if (scale - 1.0).abs() > 0.01 || rotation.abs() > 0.5 => {
                warped = (
                    self.anchor.warped(scale, rotation),
                    self.adaptive.warped(scale, rotation),
                );
                (&warped.0, &warped.1)
            }
            _ => (&self.anchor, &self.adaptive),
        };
        let hit = search(frame, integral, anchor, adaptive, predicted, radius);
        match hit {
            Some(hit) if hit.score >= LOST_SCORE_THRESHOLD => {
                let measured_velocity = [hit.point[0] - self.pos[0], hit.point[1] - self.pos[1]];
                // Light smoothing keeps the prediction stable
                // without lagging real acceleration much; after a
                // lost stretch the measured velocity spans several
                // frames, so trust it less.
                let blend = if self.lost_frames > 0 { 0.3 } else { 0.6 };
                self.velocity = [
                    self.velocity[0] + (measured_velocity[0] - self.velocity[0]) * blend,
                    self.velocity[1] + (measured_velocity[1] - self.velocity[1]) * blend,
                ];
                self.pos = hit.point;
                self.lost_frames = 0;
                if hit.score >= TEMPLATE_UPDATE_MIN_SCORE {
                    self.update_adaptive(frame, hit.point, warp);
                }
                (hit.point, hit.score.clamp(0.0, 1.0))
            }
            other => {
                let score = other.map(|h| h.score).unwrap_or(0.0);
                self.pos = predicted;
                self.lost_frames += 1;
                (predicted, score.clamp(0.0, 1.0))
            }
        }
    }

    /// Slowly blends the adaptive template towards the patch at
    /// `point`. With a warp estimate the patch is sampled
    /// unwarped (subject-local coordinates), keeping the adaptive
    /// template in start-frame appearance space like the anchor.
    fn update_adaptive(&mut self, frame: &GrayFrame, point: [f64; 2], warp: Option<(f64, f64)>) {
        let size = self.adaptive.size;
        let alpha = TEMPLATE_UPDATE_ALPHA;
        match warp {
            Some((scale, rotation)) if (scale - 1.0).abs() > 0.01 || rotation.abs() > 0.5 => {
                let rad = rotation.to_radians();
                let (sin, cos) = rad.sin_cos();
                let co = self.adaptive.centre_offset;
                for ty in 0..size {
                    for tx in 0..size {
                        // Template offset -> frame position of that
                        // subject-local point now.
                        let ux = tx as f64 - co[0];
                        let uy = ty as f64 - co[1];
                        let fx = point[0] + scale * (ux * cos - uy * sin);
                        let fy = point[1] + scale * (ux * sin + uy * cos);
                        if let Some(v) = sample_frame(frame, fx, fy) {
                            let t = &mut self.adaptive.px[ty * size + tx];
                            *t += alpha * (v - *t);
                        }
                    }
                }
            }
            _ => {
                if frame.width < size || frame.height < size {
                    return;
                }
                let max_ox = (frame.width - size) as i64;
                let max_oy = (frame.height - size) as i64;
                let ox = ((point[0] - self.adaptive.centre_offset[0]).round() as i64)
                    .clamp(0, max_ox) as usize;
                let oy = ((point[1] - self.adaptive.centre_offset[1]).round() as i64)
                    .clamp(0, max_oy) as usize;
                for ty in 0..size {
                    let frame_row = &frame.data
                        [(oy + ty) * frame.width + ox..(oy + ty) * frame.width + ox + size];
                    let tmpl_row = &mut self.adaptive.px[ty * size..(ty + 1) * size];
                    for (t, p) in tmpl_row.iter_mut().zip(frame_row.iter()) {
                        *t += alpha * (*p as f32 - *t);
                    }
                }
            }
        }
        self.adaptive.recompute_stats();
    }
}

// ---------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------

fn validate(req: &TrackRequest) -> Result<(), MediaError> {
    let fail = |msg: &str| MediaError::TrackingFailed(msg.to_string());
    if req.points.is_empty() || req.points.len() > 2 {
        return Err(fail("追跡点は1点または2点を指定してください"));
    }
    if req
        .points
        .iter()
        .any(|p| !p[0].is_finite() || !p[1].is_finite())
    {
        return Err(fail("追跡点の座標が不正です"));
    }
    if req.points.len() == 2 {
        let d = (req.points[1][0] - req.points[0][0]).hypot(req.points[1][1] - req.points[0][1]);
        if d < 12.0 {
            return Err(fail(
                "2つの追跡点が近すぎます。拡大率と回転を測るため、離れた2点を選んでください",
            ));
        }
    }
    if req.media.kind != MediaKind::Video {
        return Err(fail("動画クリップだけが追跡できます"));
    }
    if req.media.width == 0 || req.media.height == 0 {
        return Err(fail("素材の解像度が取得できていません"));
    }
    if req.project_width == 0
        || req.project_height == 0
        || req.project_fps <= 0.0
        || !req.project_fps.is_finite()
    {
        return Err(fail("プロジェクトの解像度またはフレームレートが不正です"));
    }
    if req.clip.freeze_at.is_some() {
        return Err(fail(
            "フリーズフレームのクリップは追跡できません（映像が静止しています）",
        ));
    }
    if req.clip.has_speed_ramp() {
        return Err(fail(
            "速度ランプ（速度キーフレーム）のあるクリップは追跡できません。速度を一定にしてから解析してください",
        ));
    }
    if req.template_size <= 0.0 || !req.template_size.is_finite() {
        return Err(fail("テンプレートサイズが不正です"));
    }
    if req.search_range <= 0.0 || !req.search_range.is_finite() {
        return Err(fail("探索範囲が不正です"));
    }
    if !req.start_time.is_finite()
        || req.start_time < req.clip.timeline_start - ves_core::EPS
        || req.start_time > req.clip.timeline_end() + ves_core::EPS
    {
        return Err(fail("解析開始時刻がクリップの範囲外です"));
    }
    if req.clip.duration <= ves_core::EPS {
        return Err(fail("クリップの長さがありません"));
    }
    Ok(())
}

// ---------------------------------------------------------------------
// Frame streaming + analysis
// ---------------------------------------------------------------------

/// Sample times for one direction, starting at `start_time` and
/// stepping by `1/fps` towards `end_time` (inclusive). The first
/// entry is exactly `start_time`.
fn sample_times(start_time: f64, end_time: f64, fps: f64) -> Vec<f64> {
    let span = (end_time - start_time).abs();
    let steps = (span * fps).floor() as usize;
    let dir = if end_time >= start_time { 1.0 } else { -1.0 };
    (0..=steps)
        .map(|k| start_time + dir * k as f64 / fps)
        .collect()
}

/// Runs one direction of the analysis, streaming decoded frames
/// from ffmpeg. `times` are the timeline sample times in tracking
/// order (first = start). `progress` receives the fraction of
/// *this* run's frames done; the caller rescales.
#[allow(clippy::too_many_arguments)]
fn analyze_direction(
    req: &TrackRequest,
    times: &[f64],
    analysis_w: u32,
    analysis_h: u32,
    template_size: usize,
    search_radius: f64,
    start_points_source: &[[f64; 2]],
    progress: &dyn Fn(f64),
    cancel: &AtomicBool,
) -> Result<Vec<TrackingSample>, MediaError> {
    let clip = req.clip;
    let media = req.media;
    let n = times.len();
    let src_first = clip.source_time_at(times[0]);
    let src_last = clip.source_time_at(times[n - 1]);
    // One timeline frame of source time, as decode margin so the
    // fps filter can emit the final sample.
    let margin = clip.speed.abs().max(0.01) / req.project_fps + 0.05;
    // Seek half a source frame early so the first decoded frame
    // is the one *nearest* src_first (not merely the first after
    // it) when start_time is not frame-aligned.
    let half_frame = if media.fps > 0.0 {
        0.5 / media.fps
    } else {
        0.0
    };
    let (decode_start, decode_dur, reversed) = if src_last >= src_first {
        (
            (src_first - half_frame).max(0.0),
            (src_last - src_first) + margin + half_frame,
            false,
        )
    } else {
        // Extra margin goes on the low side so that after the
        // reverse filter the first frame is still src_first; the
        // high side extends half a frame for the same nearest-
        // frame reason.
        let lo = (src_last - margin).max(0.0);
        (lo, src_first - lo + half_frame, true)
    };
    let decode_start = decode_start.max(0.0);

    let mut filters = String::from("setpts=PTS-STARTPTS");
    if reversed {
        filters.push_str(",reverse,setpts=PTS-STARTPTS");
    }
    // Retime source seconds to timeline seconds, then sample at
    // the project frame rate.
    filters.push_str(&format!(
        ",setpts=PTS/{:.6},fps={:.6},scale={}:{}:flags=bilinear,format=gray",
        clip.speed.abs().max(0.01),
        req.project_fps,
        analysis_w,
        analysis_h
    ));

    let mut child = req
        .tools
        .ffmpeg_command()
        .args(["-v", "error", "-nostdin"])
        .args(["-ss", &format!("{decode_start:.6}")])
        .args(["-t", &format!("{decode_dur:.6}")])
        .arg("-i")
        .arg(&media.path)
        .args([
            "-an", "-vf", &filters, "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| MediaError::Io(e.to_string()))?;

    // Drain stderr on a thread so a chatty ffmpeg cannot block on
    // a full pipe; keep only the tail for error reporting.
    let stderr_thread = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                match stderr.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        buf.extend_from_slice(&chunk[..read]);
                        if buf.len() > 8192 {
                            buf.drain(..buf.len() - 8192);
                        }
                    }
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
    });

    let frame_bytes = (analysis_w * analysis_h) as usize;
    let kx = analysis_w as f64 / media.width as f64;
    let ky = analysis_h as f64 / media.height as f64;
    let start_points_analysis: Vec<[f64; 2]> = start_points_source
        .iter()
        .map(|p| [p[0] * kx, p[1] * ky])
        .collect();
    // Two-point reference in canvas space at the start time, for
    // relative scale/rotation.
    let initial_pair_canvas: Option<[[f64; 2]; 2]> = if req.points.len() == 2 {
        Some([req.points[0], req.points[1]])
    } else {
        None
    };

    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut trackers: Vec<PointTracker> = Vec::new();
    let mut samples: Vec<TrackingSample> = Vec::with_capacity(n);
    let mut prev_rotation = 0.0f64;
    let mut prev_scale = 1.0f64;
    let mut failure: Option<MediaError> = None;

    for (k, &t) in times.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            failure = Some(MediaError::Cancelled);
            break;
        }
        let mut data = vec![0u8; frame_bytes];
        if stdout.read_exact(&mut data).is_err() {
            // The final sample can sit exactly on the clip end;
            // when the clip also ends at the media end there is no
            // source frame there (the last real frame is one frame
            // earlier). That one missing tail sample must not fail
            // the whole analysis — the samples up to the previous
            // frame are complete. A gap anywhere earlier is a real
            // decode failure and stays an error.
            if k == n - 1 && k > 0 {
                break;
            }
            failure = Some(MediaError::TrackingFailed(format!(
                "映像フレームを取得できませんでした（{}フレーム目）",
                k + 1
            )));
            break;
        }
        let frame = GrayFrame {
            width: analysis_w as usize,
            height: analysis_h as usize,
            data,
        };
        if k == 0 {
            for (i, point) in start_points_analysis.iter().enumerate() {
                match PointTracker::new(&frame, *point, template_size, search_radius, i) {
                    Ok(tracker) => trackers.push(tracker),
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
            if failure.is_some() {
                break;
            }
        }
        let integral = Integral::build(&frame);
        let transform = clip.transform_at(t);
        let mut canvas_points: Vec<[f64; 2]> = Vec::with_capacity(trackers.len());
        let mut confidence = 1.0f64;
        for tracker in trackers.iter_mut() {
            let (pos_analysis, conf) = if k == 0 {
                (tracker.pos, 1.0)
            } else {
                let warp = if initial_pair_canvas.is_some() {
                    Some((prev_scale, prev_rotation))
                } else {
                    None
                };
                tracker.step(&frame, &integral, warp)
            };
            confidence = confidence.min(conf);
            let source_point = [pos_analysis[0] / kx, pos_analysis[1] / ky];
            canvas_points.push(source_point_to_canvas(
                source_point,
                &transform,
                req.project_width,
                req.project_height,
                media.width,
                media.height,
            ));
        }
        let sample = match initial_pair_canvas {
            Some(initial) => {
                let current = [canvas_points[0], canvas_points[1]];
                let (mid, scale, rotation) = two_point_transform(initial, current);
                // Unwrap rotation so a continuously turning
                // subject accumulates past ±180°.
                let mut rotation = rotation;
                while rotation - prev_rotation > 180.0 {
                    rotation -= 360.0;
                }
                while rotation - prev_rotation < -180.0 {
                    rotation += 360.0;
                }
                prev_rotation = rotation;
                prev_scale = scale;
                TrackingSample {
                    t,
                    x: mid[0],
                    y: mid[1],
                    scale,
                    rotation_deg: rotation,
                    confidence,
                }
            }
            None => TrackingSample {
                t,
                x: canvas_points[0][0],
                y: canvas_points[0][1],
                scale: 1.0,
                rotation_deg: 0.0,
                confidence,
            },
        };
        samples.push(sample);
        progress((k + 1) as f64 / n as f64);
    }

    // We have every frame we need (or failed): stop ffmpeg rather
    // than letting it decode the margin.
    let _ = child.kill();
    let _ = child.wait();
    let stderr_tail = stderr_thread
        .map(|handle| handle.join().unwrap_or_default())
        .unwrap_or_default();

    if let Some(mut error) = failure {
        if let MediaError::TrackingFailed(msg) = &mut error {
            let tail = stderr_tail.trim().lines().last().unwrap_or("").trim();
            if !tail.is_empty() && msg.contains("フレームを取得できませんでした") {
                *msg = format!("{msg}: {tail}");
            }
        }
        return Err(error);
    }
    Ok(samples)
}

/// Analyses a motion track.
///
/// Returns samples sorted by timeline time, covering from the clip
/// start / `start_time` to `start_time` / the clip end depending on
/// `direction` ([`TrackDirection::Both`] covers the whole clip).
/// The sample at `start_time` has `scale == 1.0`,
/// `rotation_deg == 0.0`, `confidence == 1.0`, and its position is
/// the picked point (or the two points' midpoint).
///
/// `progress` is called with 0.0..=1.0 as frames are processed
/// (monotonic; ends at 1.0 on success). Setting `cancel` stops the
/// analysis at the next frame boundary and returns
/// [`MediaError::Cancelled`] — partial results are *not* returned,
/// so a cancelled analysis never looks like a complete one.
///
/// Errors are [`MediaError::TrackingFailed`] with a user-facing
/// Japanese message (freeze frame, speed ramp, flat template,
/// point outside the picture, decode failure, …),
/// [`MediaError::Cancelled`], or [`MediaError::Io`] when ffmpeg
/// cannot be started.
pub fn analyze_tracking(
    req: &TrackRequest,
    progress: &dyn Fn(f64),
    cancel: &AtomicBool,
) -> Result<Vec<TrackingSample>, MediaError> {
    validate(req)?;
    let clip = req.clip;
    let media = req.media;
    let start_time = req
        .start_time
        .clamp(clip.timeline_start, clip.timeline_end());

    // Canvas points -> source points at the start time.
    let transform0 = clip.transform_at(start_time);
    let start_points_source: Vec<[f64; 2]> = req
        .points
        .iter()
        .map(|p| {
            canvas_point_to_source(
                *p,
                &transform0,
                req.project_width,
                req.project_height,
                media.width,
                media.height,
            )
        })
        .collect();
    for (i, p) in start_points_source.iter().enumerate() {
        if p[0] < 0.0 || p[0] >= media.width as f64 || p[1] < 0.0 || p[1] >= media.height as f64 {
            return Err(MediaError::TrackingFailed(format!(
                "追跡点{}が映像の範囲外です。映像の中の点を選んでください",
                i + 1
            )));
        }
    }

    let (analysis_w, analysis_h) = analysis_size(media.width, media.height, req.analysis_long_edge);
    // Canvas px -> analysis px: divide by the display scale
    // (fit × transform scale at the start), then apply the
    // analysis downscale. (Per-axis analysis factors are equal up
    // to rounding; use the x factor.)
    let display_scale = fit_scale(
        req.project_width,
        req.project_height,
        media.width,
        media.height,
    ) * transform0.scale.abs().max(1e-6);
    let canvas_to_analysis = (analysis_w as f64 / media.width as f64) / display_scale;
    let max_template = (analysis_w.min(analysis_h) as i64).clamp(11, 201);
    let template_size =
        ((req.template_size * canvas_to_analysis).round() as i64).clamp(11, max_template);
    // Odd sizes keep the patch centred on the point.
    let template_size = if template_size % 2 == 0 {
        template_size + 1
    } else {
        template_size
    } as usize;
    let search_radius = (req.search_range * canvas_to_analysis).clamp(2.0, 4096.0);

    let forward_times = sample_times(start_time, clip.timeline_end(), req.project_fps);
    let backward_times = sample_times(start_time, clip.timeline_start, req.project_fps);
    let (run_forward, run_backward) = match req.direction {
        TrackDirection::Forward => (true, false),
        TrackDirection::Backward => (false, true),
        TrackDirection::Both => (true, true),
    };
    let total_frames = (if run_forward { forward_times.len() } else { 0 })
        + (if run_backward {
            backward_times.len()
        } else {
            0
        });
    let mut done_frames = 0usize;
    let mut all: Vec<TrackingSample> = Vec::new();

    // Forward first so that in Both mode the start sample comes
    // from the forward run (identical either way).
    for (run, times) in [
        (run_forward, &forward_times),
        (run_backward, &backward_times),
    ] {
        if !run {
            continue;
        }
        let base = done_frames;
        let total = total_frames.max(1) as f64;
        let run_len = times.len() as f64;
        let samples = analyze_direction(
            req,
            times,
            analysis_w,
            analysis_h,
            template_size,
            search_radius,
            &start_points_source,
            &|fraction| progress((base as f64 + fraction * run_len) / total),
            cancel,
        )?;
        done_frames += times.len();
        all.extend(samples);
    }

    all.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap_or(std::cmp::Ordering::Equal));
    all.dedup_by(|later, earlier| (later.t - earlier.t).abs() <= ves_core::EPS);
    progress(1.0);
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use ves_core::{ClipId, Interp, KeyframeProp, MediaId};

    /// Deterministic pseudo-random texture value for block
    /// coordinates (multi-scale: 4px blocks over a smooth ramp).
    fn texture(x: f64, y: f64) -> u8 {
        let bx = (x / 4.0).floor() as i64;
        let by = (y / 4.0).floor() as i64;
        let mut h = (bx.wrapping_mul(374_761_393) ^ by.wrapping_mul(668_265_263)) as u32;
        h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
        let block = ((h ^ (h >> 16)) % 160) as f64;
        (40.0 + block + 30.0 * (x * 0.05).sin() + 20.0 * (y * 0.07).cos()).clamp(0.0, 255.0) as u8
    }

    /// Frame filled with `texture` sampled at `(x + dx, y + dy)`
    /// (bilinear), i.e. the texture shifted by `(-dx, -dy)`.
    fn textured_frame(width: usize, height: usize, dx: f64, dy: f64) -> GrayFrame {
        let mut data = vec![0u8; width * height];
        for y in 0..height {
            for x in 0..width {
                let sx = x as f64 + dx;
                let sy = y as f64 + dy;
                let x0 = sx.floor();
                let y0 = sy.floor();
                let fx = sx - x0;
                let fy = sy - y0;
                let v = |xx: f64, yy: f64| texture(xx, yy) as f64;
                let value = v(x0, y0) * (1.0 - fx) * (1.0 - fy)
                    + v(x0 + 1.0, y0) * fx * (1.0 - fy)
                    + v(x0, y0 + 1.0) * (1.0 - fx) * fy
                    + v(x0 + 1.0, y0 + 1.0) * fx * fy;
                data[y * width + x] = value.round().clamp(0.0, 255.0) as u8;
            }
        }
        GrayFrame {
            width,
            height,
            data,
        }
    }

    #[test]
    fn ncc_finds_exact_integer_shift() {
        let frame_a = textured_frame(200, 160, 0.0, 0.0);
        let point = [80.0, 70.0];
        let tracker = PointTracker::new(&frame_a, point, 41, 32.0, 0).unwrap();
        // Texture moved +13 px right, -9 px up in frame B.
        let frame_b = textured_frame(200, 160, -13.0, 9.0);
        let integral = Integral::build(&frame_b);
        let hit = search(
            &frame_b,
            &integral,
            &tracker.anchor,
            &tracker.adaptive,
            point,
            32.0,
        )
        .unwrap();
        eprintln!(
            "integer shift: found ({:.3}, {:.3}) score {:.4}",
            hit.point[0], hit.point[1], hit.score
        );
        assert!((hit.point[0] - 93.0).abs() < 0.25, "x {}", hit.point[0]);
        assert!((hit.point[1] - 61.0).abs() < 0.25, "y {}", hit.point[1]);
        assert!(hit.score > 0.99, "score {}", hit.score);
    }

    #[test]
    fn ncc_subpixel_half_pixel_shift() {
        let frame_a = textured_frame(200, 160, 0.0, 0.0);
        let point = [80.0, 70.0];
        let tracker = PointTracker::new(&frame_a, point, 41, 16.0, 0).unwrap();
        // Texture moved +5.5 px right, +3.5 px down.
        let frame_b = textured_frame(200, 160, -5.5, -3.5);
        let integral = Integral::build(&frame_b);
        let hit = search(
            &frame_b,
            &integral,
            &tracker.anchor,
            &tracker.adaptive,
            point,
            16.0,
        )
        .unwrap();
        eprintln!(
            "subpixel shift: found ({:.3}, {:.3}) expected (85.5, 73.5) score {:.4}",
            hit.point[0], hit.point[1], hit.score
        );
        assert!((hit.point[0] - 85.5).abs() < 0.3, "x {}", hit.point[0]);
        assert!((hit.point[1] - 73.5).abs() < 0.3, "y {}", hit.point[1]);
        assert!(hit.score > 0.85, "score {}", hit.score);
    }

    #[test]
    fn ncc_brightness_offset_and_gain_still_matches() {
        // NCC is invariant to affine brightness change; verify the
        // implementation really is (a plain SSD matcher would fail).
        let frame_a = textured_frame(200, 160, 0.0, 0.0);
        let point = [80.0, 70.0];
        let tracker = PointTracker::new(&frame_a, point, 41, 24.0, 0).unwrap();
        let mut frame_b = textured_frame(200, 160, -7.0, -4.0);
        for p in frame_b.data.iter_mut() {
            *p = ((*p as f64) * 0.6 + 70.0).clamp(0.0, 255.0) as u8;
        }
        let integral = Integral::build(&frame_b);
        let hit = search(
            &frame_b,
            &integral,
            &tracker.anchor,
            &tracker.adaptive,
            point,
            24.0,
        )
        .unwrap();
        assert!((hit.point[0] - 87.0).abs() < 0.3, "x {}", hit.point[0]);
        assert!((hit.point[1] - 74.0).abs() < 0.3, "y {}", hit.point[1]);
        assert!(hit.score > 0.95, "score {}", hit.score);
    }

    #[test]
    fn coordinate_conversion_roundtrip_with_letterbox_scale_rotation() {
        // 4:3 source in a 16:9 canvas (letterbox), clip scaled and
        // rotated and offset.
        let transform = Transform {
            x: 120.0,
            y: -45.0,
            scale: 1.7,
            rotation_deg: 25.0,
            opacity: 1.0,
        };
        assert!((fit_scale(1920, 1080, 1440, 1080) - 1.0).abs() < 1e-12);
        for source in [[0.0, 0.0], [720.0, 540.0], [1439.0, 1079.0], [300.0, 900.0]] {
            let canvas = source_point_to_canvas(source, &transform, 1920, 1080, 1440, 1080);
            let back = canvas_point_to_source(canvas, &transform, 1920, 1080, 1440, 1080);
            assert!(
                (back[0] - source[0]).abs() < 1e-9 && (back[1] - source[1]).abs() < 1e-9,
                "source {source:?} -> canvas {canvas:?} -> {back:?}"
            );
        }
        // Centre of the source maps to the transform offset.
        let centre = source_point_to_canvas([720.0, 540.0], &transform, 1920, 1080, 1440, 1080);
        assert!((centre[0] - 120.0).abs() < 1e-9 && (centre[1] + 45.0).abs() < 1e-9);
        // Identity transform, matching aspect: source (0,0) is the
        // canvas top-left = (-960, -540) centre-origin.
        let corner =
            source_point_to_canvas([0.0, 0.0], &Transform::default(), 1920, 1080, 1920, 1080);
        assert_eq!(corner, [-960.0, -540.0]);
        // Clockwise rotation: a point right of centre moves down.
        let rotated = source_point_to_canvas(
            [1920.0, 540.0],
            &Transform {
                rotation_deg: 90.0,
                ..Transform::default()
            },
            1920,
            1080,
            1920,
            1080,
        );
        assert!(
            rotated[0].abs() < 1e-9 && (rotated[1] - 960.0).abs() < 1e-9,
            "{rotated:?}"
        );
    }

    #[test]
    fn analysis_size_caps_long_edge() {
        assert_eq!(analysis_size(1920, 1080, 960), (960, 540));
        assert_eq!(analysis_size(3840, 2160, 960), (960, 540));
        assert_eq!(analysis_size(640, 360, 960), (640, 360));
        assert_eq!(analysis_size(1080, 1920, 960), (540, 960));
        assert_eq!(analysis_size(1280, 720, 960), (960, 540));
    }

    fn dummy_tools() -> FfmpegTools {
        FfmpegTools {
            ffmpeg: PathBuf::from("/nonexistent/ffmpeg"),
            ffprobe: PathBuf::from("/nonexistent/ffprobe"),
        }
    }

    fn dummy_media() -> Media {
        Media {
            id: MediaId(1),
            path: "/nonexistent/movie.mp4".into(),
            kind: MediaKind::Video,
            duration: 10.0,
            width: 640,
            height: 360,
            fps: 30.0,
            has_audio: false,
            proxy_path: None,
        }
    }

    fn request<'a>(tools: &'a FfmpegTools, clip: &'a Clip, media: &'a Media) -> TrackRequest<'a> {
        TrackRequest {
            tools,
            project_width: 640,
            project_height: 360,
            project_fps: 30.0,
            clip,
            media,
            points: vec![[0.0, 0.0]],
            template_size: 96.0,
            search_range: 64.0,
            start_time: 1.0,
            direction: TrackDirection::Forward,
            analysis_long_edge: DEFAULT_ANALYSIS_LONG_EDGE,
        }
    }

    #[test]
    fn validation_rejects_freeze_ramp_and_bad_requests() {
        let tools = dummy_tools();
        let media = dummy_media();
        let cancel = AtomicBool::new(false);
        let run = |clip: &Clip, tweak: &dyn Fn(&mut TrackRequest)| {
            let mut req = request(&tools, clip, &media);
            tweak(&mut req);
            analyze_tracking(&req, &|_| {}, &cancel)
                .unwrap_err()
                .to_string()
        };

        // Freeze frame.
        let mut clip = Clip::new_media(ClipId(2), MediaId(1), 0.0, 0.0, 5.0);
        clip.freeze_at = Some(2.0);
        let msg = run(&clip, &|_| {});
        assert!(msg.contains("フリーズ"), "{msg}");

        // Speed ramp.
        let mut clip = Clip::new_media(ClipId(2), MediaId(1), 0.0, 0.0, 5.0);
        clip.keyframes
            .set(KeyframeProp::Speed, 0.0, 1.0, Interp::Linear);
        clip.keyframes
            .set(KeyframeProp::Speed, 5.0, 2.0, Interp::Linear);
        let msg = run(&clip, &|_| {});
        assert!(msg.contains("速度ランプ"), "{msg}");

        let clip = Clip::new_media(ClipId(2), MediaId(1), 0.0, 0.0, 5.0);
        // Start time outside the clip.
        let msg = run(&clip, &|r| r.start_time = 99.0);
        assert!(msg.contains("範囲外"), "{msg}");
        // No points / three points.
        let msg = run(&clip, &|r| r.points = vec![]);
        assert!(msg.contains("1点または2点"), "{msg}");
        let msg = run(&clip, &|r| {
            r.points = vec![[0.0, 0.0], [50.0, 0.0], [100.0, 0.0]]
        });
        assert!(msg.contains("1点または2点"), "{msg}");
        // Two points too close.
        let msg = run(&clip, &|r| r.points = vec![[0.0, 0.0], [5.0, 0.0]]);
        assert!(msg.contains("近すぎ"), "{msg}");
        // Point outside the picture (canvas 640 wide, x=1000 is off).
        let msg = run(&clip, &|r| r.points = vec![[1000.0, 0.0]]);
        assert!(msg.contains("映像の範囲外"), "{msg}");
        // Image media.
        let mut image = dummy_media();
        image.kind = MediaKind::Image;
        let req = request(&tools, &clip, &image);
        let msg = analyze_tracking(&req, &|_| {}, &cancel)
            .unwrap_err()
            .to_string();
        assert!(msg.contains("動画クリップ"), "{msg}");
    }

    #[test]
    fn flat_template_is_refused() {
        let frame = GrayFrame {
            width: 200,
            height: 160,
            data: vec![128u8; 200 * 160],
        };
        let err = PointTracker::new(&frame, [100.0, 80.0], 41, 32.0, 0)
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("無地"), "{err}");
    }

    #[test]
    fn sample_times_cover_span_inclusively() {
        let times = sample_times(1.0, 3.0, 30.0);
        assert_eq!(times.len(), 61);
        assert_eq!(times[0], 1.0);
        assert!((times[60] - 3.0).abs() < 1e-9);
        let back = sample_times(3.0, 1.0, 30.0);
        assert_eq!(back.len(), 61);
        assert_eq!(back[0], 3.0);
        assert!((back[60] - 1.0).abs() < 1e-9);
        // Span not a whole number of frames: last sample inside.
        let times = sample_times(0.0, 1.05, 30.0);
        assert_eq!(times.len(), 32);
        assert!(times[31] <= 1.05);
    }
}
