//! Project data model.
//!
//! The model is deliberately plain data (serde-serialisable) so that the
//! project file (`.kirihari`, JSON; legacy `.vesproj` also readable)
//! is just a dump of [`Project`]. Editing
//! operations live in [`crate::editor`]; this module only defines the
//! shapes and small derived helpers.
//!
//! Phase 2 additions (multi-track audio params, keyframed transforms,
//! text clips, transitions, effects, clip speed, audio fades, markers)
//! all carry `#[serde(default)]` so project files written by v0.2.0
//! still load: a legacy clip's flat `media_id` / `opacity` fields are
//! migrated into [`ClipKind::Media`] / [`Transform::opacity`] on read
//! (see the manual `Deserialize` impl for [`Clip`]).

use serde::{Deserialize, Serialize};

/// Tolerance (seconds) for time comparisons. Two clips that touch at a
/// boundary (one ends exactly where the next starts) must not be treated
/// as overlapping because of floating point noise.
pub const EPS: f64 = 1e-6;

/// Clip speed limits (Phase 2). `1.0` is normal speed.
pub const MIN_SPEED: f64 = 0.25;
pub const MAX_SPEED: f64 = 4.0;

/// Track volume limit (linear gain; 1.0 = unity).
pub const MAX_TRACK_VOLUME: f64 = 1.5;

/// Resolution presets offered by the project-settings UI
/// (width, height): 1080p, 720p, vertical 9:16, 4K.
pub const RESOLUTION_PRESETS: [(u32, u32); 4] =
    [(1920, 1080), (1280, 720), (1080, 1920), (3840, 2160)];

/// Frame-rate presets offered by the project-settings UI.
pub const FPS_PRESETS: [f64; 3] = [24.0, 30.0, 60.0];

macro_rules! id_type {
    ($name:ident) => {
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        pub struct $name(pub u64);
    };
}

id_type!(MediaId);
id_type!(TrackId);
id_type!(ClipId);
id_type!(TransitionId);

fn default_one() -> f64 {
    1.0
}

fn default_true() -> bool {
    true
}

fn default_marker_color() -> [u8; 4] {
    [255, 200, 0, 255]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    Video,
    Audio,
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackKind {
    Video,
    Audio,
}

/// A source file referenced by the project. The file itself is never
/// modified (non-destructive editing).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Media {
    pub id: MediaId,
    /// Path as stored in the project file. Kept as a string so project
    /// files stay readable and portable.
    pub path: String,
    pub kind: MediaKind,
    /// Length in seconds. For images this is 0.0 and means "unbounded":
    /// an image clip may have any duration.
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub has_audio: bool,
    /// Generated proxy file (720p/540p editing copy), when one has
    /// been made. Preview/scrub use it when [`Project::use_proxies`]
    /// is on; export always uses [`Media::path`]. `None` in project
    /// files written before Phase 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_path: Option<String>,
}

impl Media {
    /// Display name derived from the file name part of the path.
    pub fn display_name(&self) -> &str {
        let path = self.path.as_str();
        let cut = path.rfind(['/', '\\']).map(|i| i + 1).unwrap_or(0);
        &path[cut..]
    }

    /// Whether a source range `[source_in, source_in + source_duration)`
    /// fits inside this media. `source_duration` is in *source* seconds
    /// (timeline duration × clip speed). Images accept any range.
    pub fn range_fits(&self, source_in: f64, source_duration: f64) -> bool {
        if source_in < -EPS || source_duration <= EPS {
            return false;
        }
        match self.kind {
            MediaKind::Image => true,
            _ => source_in + source_duration <= self.duration + EPS,
        }
    }
}

/// Static placement of a clip's picture on the project canvas.
///
/// `x` / `y` are the offset of the clip's centre from the canvas centre,
/// in project-resolution pixels. `scale` is a uniform multiplier on top
/// of the fit-to-canvas size, `rotation_deg` is clockwise degrees, and
/// `opacity` is 0.0 (transparent) .. 1.0 (opaque). Keyframes (see
/// [`Keyframes`]) override these values over time; the struct holds the
/// static fallback used where a property has no keyframes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Transform {
    pub x: f64,
    pub y: f64,
    pub scale: f64,
    pub rotation_deg: f64,
    pub opacity: f64,
}

impl Default for Transform {
    fn default() -> Self {
        Transform {
            x: 0.0,
            y: 0.0,
            scale: 1.0,
            rotation_deg: 0.0,
            opacity: 1.0,
        }
    }
}

/// How a keyframed value travels from one keyframe to the next. The
/// interpolation stored on a keyframe governs the segment *after* it.
/// Phase 5 added the easing family (cubic in/out, back, bounce,
/// elastic); the original three keep their exact curves so older
/// projects render identically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Interp {
    #[default]
    Linear,
    /// Keep the left keyframe's value until the next keyframe.
    Hold,
    /// Smoothstep ease (`3u² - 2u³`) across the segment.
    Smooth,
    /// Cubic ease-in (`u³`): slow start.
    EaseIn,
    /// Cubic ease-out (`1 - (1-u)³`): slow end.
    EaseOut,
    /// Cubic ease-in-out.
    EaseInOut,
    /// easeOutBack: overshoots past the target, then settles.
    Back,
    /// easeOutBounce: bounces at the target end.
    Bounce,
    /// easeOutElastic: springy oscillation around the target.
    Elastic,
}

impl Interp {
    /// Every interpolation kind, in UI presentation order.
    pub const ALL: [Interp; 9] = [
        Interp::Linear,
        Interp::Hold,
        Interp::Smooth,
        Interp::EaseIn,
        Interp::EaseOut,
        Interp::EaseInOut,
        Interp::Back,
        Interp::Bounce,
        Interp::Elastic,
    ];

    /// Eased progress for segment-local `u` in 0..=1. `Hold` is
    /// handled by the caller (it never reaches the next value), but
    /// returns 0 here for completeness. Back/Bounce/Elastic may
    /// return values outside 0..=1 (overshoot) — that is the point.
    /// The ffmpeg expression generator in ves-media mirrors these
    /// formulas exactly; unit tests pin the representative values.
    pub fn apply(&self, u: f64) -> f64 {
        let u = u.clamp(0.0, 1.0);
        match self {
            Interp::Linear => u,
            Interp::Hold => 0.0,
            Interp::Smooth => u * u * (3.0 - 2.0 * u),
            Interp::EaseIn => u * u * u,
            Interp::EaseOut => {
                let v = 1.0 - u;
                1.0 - v * v * v
            }
            Interp::EaseInOut => {
                if u < 0.5 {
                    4.0 * u * u * u
                } else {
                    let v = -2.0 * u + 2.0;
                    1.0 - v * v * v / 2.0
                }
            }
            Interp::Back => {
                const C1: f64 = 1.70158;
                const C3: f64 = C1 + 1.0;
                let v = u - 1.0;
                1.0 + C3 * v * v * v + C1 * v * v
            }
            Interp::Bounce => {
                const N1: f64 = 7.5625;
                const D1: f64 = 2.75;
                if u < 1.0 / D1 {
                    N1 * u * u
                } else if u < 2.0 / D1 {
                    let v = u - 1.5 / D1;
                    N1 * v * v + 0.75
                } else if u < 2.5 / D1 {
                    let v = u - 2.25 / D1;
                    N1 * v * v + 0.9375
                } else {
                    let v = u - 2.625 / D1;
                    N1 * v * v + 0.984375
                }
            }
            Interp::Elastic => {
                if u <= 0.0 {
                    0.0
                } else if u >= 1.0 {
                    1.0
                } else {
                    let c4 = 2.0 * std::f64::consts::PI / 3.0;
                    (-10.0 * u).exp2() * ((u * 10.0 - 0.75) * c4).sin() + 1.0
                }
            }
        }
    }
}

/// One keyframe. `t` is clip-relative seconds (0 = clip start).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Keyframe {
    pub t: f64,
    pub v: f64,
    #[serde(default)]
    pub interp: Interp,
}

/// The animatable clip properties that can carry keyframes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyframeProp {
    PosX,
    PosY,
    Scale,
    Rotation,
    Opacity,
    Volume,
    /// Playback speed (Phase 5 speed ramp). Values are speed
    /// multipliers; the clip's static `speed` is the fallback.
    Speed,
}

/// Per-property keyframe lists for one clip. Each list is kept sorted
/// by `t` (the editor maintains this; [`Keyframes::set`] inserts in
/// order and replaces a keyframe at the same time).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Keyframes {
    pub pos_x: Vec<Keyframe>,
    pub pos_y: Vec<Keyframe>,
    pub scale: Vec<Keyframe>,
    pub rotation: Vec<Keyframe>,
    pub opacity: Vec<Keyframe>,
    pub volume: Vec<Keyframe>,
    /// Speed-ramp keyframes (Phase 5). Empty in older projects.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub speed: Vec<Keyframe>,
}

impl Keyframes {
    pub fn get(&self, prop: KeyframeProp) -> &Vec<Keyframe> {
        match prop {
            KeyframeProp::PosX => &self.pos_x,
            KeyframeProp::PosY => &self.pos_y,
            KeyframeProp::Scale => &self.scale,
            KeyframeProp::Rotation => &self.rotation,
            KeyframeProp::Opacity => &self.opacity,
            KeyframeProp::Volume => &self.volume,
            KeyframeProp::Speed => &self.speed,
        }
    }

    pub fn get_mut(&mut self, prop: KeyframeProp) -> &mut Vec<Keyframe> {
        match prop {
            KeyframeProp::PosX => &mut self.pos_x,
            KeyframeProp::PosY => &mut self.pos_y,
            KeyframeProp::Scale => &mut self.scale,
            KeyframeProp::Rotation => &mut self.rotation,
            KeyframeProp::Opacity => &mut self.opacity,
            KeyframeProp::Volume => &mut self.volume,
            KeyframeProp::Speed => &mut self.speed,
        }
    }

    /// Inserts (or replaces, at the same `t` within [`EPS`]) a keyframe,
    /// keeping the list sorted by `t`.
    pub fn set(&mut self, prop: KeyframeProp, t: f64, v: f64, interp: Interp) {
        let list = self.get_mut(prop);
        if let Some(existing) = list.iter_mut().find(|k| (k.t - t).abs() <= EPS) {
            existing.t = t;
            existing.v = v;
            existing.interp = interp;
            return;
        }
        let index = list.partition_point(|k| k.t < t);
        list.insert(index, Keyframe { t, v, interp });
    }

    /// Removes the keyframe at `t` (within [`EPS`]). Returns whether
    /// one was removed.
    pub fn remove(&mut self, prop: KeyframeProp, t: f64) -> bool {
        let list = self.get_mut(prop);
        if let Some(index) = list.iter().position(|k| (k.t - t).abs() <= EPS) {
            list.remove(index);
            true
        } else {
            false
        }
    }

    pub fn clear(&mut self, prop: KeyframeProp) {
        self.get_mut(prop).clear();
    }

    pub fn is_empty(&self) -> bool {
        self.pos_x.is_empty()
            && self.pos_y.is_empty()
            && self.scale.is_empty()
            && self.rotation.is_empty()
            && self.opacity.is_empty()
            && self.volume.is_empty()
            && self.speed.is_empty()
    }

    /// Splits every property list at clip-relative time `at_rel`,
    /// returning the (left, right) keyframe sets for the two halves of
    /// a split clip. The evaluated value at the split point is baked in
    /// as the left half's final keyframe and the right half's first
    /// keyframe (at `t = 0`), so both halves keep the original
    /// animation shape; the right half's remaining keyframes shift by
    /// `-at_rel`. `transform` / `volume` supply the static fallbacks
    /// for evaluation. (For `Smooth` segments the baked point makes
    /// the curve exact at the cut and close elsewhere — the segment
    /// shape is re-eased on each side.)
    pub fn split_at(
        &self,
        at_rel: f64,
        transform: &Transform,
        volume: f64,
        speed: f64,
    ) -> (Keyframes, Keyframes) {
        let (lx, rx) = split_keyframes(&self.pos_x, at_rel, transform.x);
        let (ly, ry) = split_keyframes(&self.pos_y, at_rel, transform.y);
        let (ls, rs) = split_keyframes(&self.scale, at_rel, transform.scale);
        let (lr, rr) = split_keyframes(&self.rotation, at_rel, transform.rotation_deg);
        let (lo, ro) = split_keyframes(&self.opacity, at_rel, transform.opacity);
        let (lv, rv) = split_keyframes(&self.volume, at_rel, volume);
        let (lsp, rsp) = split_keyframes(&self.speed, at_rel, speed);
        (
            Keyframes {
                pos_x: lx,
                pos_y: ly,
                scale: ls,
                rotation: lr,
                opacity: lo,
                volume: lv,
                speed: lsp,
            },
            Keyframes {
                pos_x: rx,
                pos_y: ry,
                scale: rs,
                rotation: rr,
                opacity: ro,
                volume: rv,
                speed: rsp,
            },
        )
    }

    /// Keyframes for the remainder of a clip whose head was trimmed by
    /// `delta` timeline seconds (`delta > 0` trims, `delta < 0`
    /// extends). Trimming drops keyframes before the new head and
    /// bakes the evaluated value at `t = 0`; extending shifts every
    /// keyframe later so the animation stays aligned with the source
    /// content.
    pub fn head_trimmed(&self, delta: f64, transform: &Transform, volume: f64, speed: f64) -> Keyframes {
        if delta > EPS {
            return self.split_at(delta, transform, volume, speed).1;
        }
        if delta < -EPS {
            let shift = |list: &Vec<Keyframe>| {
                list.iter()
                    .map(|k| Keyframe {
                        t: k.t - delta,
                        ..*k
                    })
                    .collect()
            };
            return Keyframes {
                pos_x: shift(&self.pos_x),
                pos_y: shift(&self.pos_y),
                scale: shift(&self.scale),
                rotation: shift(&self.rotation),
                opacity: shift(&self.opacity),
                volume: shift(&self.volume),
                speed: shift(&self.speed),
            };
        }
        self.clone()
    }

    /// Keyframes for a clip whose tail was trimmed to `new_duration`
    /// (only meaningful when `new_duration` is shorter than the old
    /// duration): keyframes past the new end are dropped and the
    /// evaluated value at the new end is baked in.
    pub fn tail_trimmed(&self, new_duration: f64, transform: &Transform, volume: f64, speed: f64) -> Keyframes {
        self.split_at(new_duration, transform, volume, speed).0
    }

    /// Scales every keyframe time by `factor` (used when clip speed
    /// changes the timeline duration, so the animation stays aligned
    /// with the source content).
    pub fn scaled_times(&self, factor: f64) -> Keyframes {
        let scale = |list: &Vec<Keyframe>| {
            list.iter()
                .map(|k| Keyframe {
                    t: k.t * factor,
                    ..*k
                })
                .collect()
        };
        Keyframes {
            pos_x: scale(&self.pos_x),
            pos_y: scale(&self.pos_y),
            scale: scale(&self.scale),
            rotation: scale(&self.rotation),
            opacity: scale(&self.opacity),
            volume: scale(&self.volume),
            speed: scale(&self.speed),
        }
    }
}

/// Evaluates one property's keyframe list at clip-relative time `t`.
///
/// No keyframes → `static_value`. Before the first keyframe → the
/// first value; after the last → the last value. Inside a segment the
/// left keyframe's [`Interp`] governs: `Linear` lerps, `Hold` keeps
/// the left value, `Smooth` applies smoothstep (`3u² - 2u³`).
pub fn eval_keyframes(kfs: &[Keyframe], t: f64, static_value: f64) -> f64 {
    let Some(first) = kfs.first() else {
        return static_value;
    };
    if t <= first.t {
        return first.v;
    }
    let last = kfs.last().unwrap();
    if t >= last.t {
        return last.v;
    }
    let index = kfs.partition_point(|k| k.t <= t) - 1;
    let a = &kfs[index];
    let b = &kfs[index + 1];
    let span = b.t - a.t;
    if span <= EPS {
        return b.v;
    }
    let u = ((t - a.t) / span).clamp(0.0, 1.0);
    match a.interp {
        Interp::Hold => a.v,
        interp => a.v + (b.v - a.v) * interp.apply(u),
    }
}

/// Splits one property list at `at_rel`; see [`Keyframes::split_at`].
pub fn split_keyframes(
    kfs: &[Keyframe],
    at_rel: f64,
    static_value: f64,
) -> (Vec<Keyframe>, Vec<Keyframe>) {
    if kfs.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let v_at = eval_keyframes(kfs, at_rel, static_value);
    let at_keyframe = kfs.iter().find(|k| (k.t - at_rel).abs() <= EPS);
    // The interpolation governing the segment that starts at the split
    // point: the keyframe at the split if there is one, else the last
    // keyframe before it, else Linear (constant lead-in to the first
    // keyframe evaluates the same under Linear from the baked value).
    let interp_at = kfs
        .iter()
        .rfind(|k| k.t <= at_rel + EPS)
        .map(|k| k.interp)
        .unwrap_or(Interp::Linear);

    let mut left: Vec<Keyframe> = kfs.iter().filter(|k| k.t < at_rel - EPS).copied().collect();
    match at_keyframe {
        Some(k) => left.push(*k),
        None => left.push(Keyframe {
            t: at_rel,
            v: v_at,
            interp: Interp::Hold,
        }),
    }

    let mut right = vec![Keyframe {
        t: 0.0,
        v: v_at,
        interp: interp_at,
    }];
    right.extend(kfs.iter().filter(|k| k.t > at_rel + EPS).map(|k| Keyframe {
        t: k.t - at_rel,
        ..*k
    }));
    (left, right)
}

/// One outline (縁取り) layer of a telop. Layers are drawn
/// outermost-first in list order reversed: `outlines[0]` is the
/// innermost layer (closest to the glyphs), later entries wrap
/// around earlier ones. Widths are pixels at project resolution.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutlineLayer {
    pub width: f64,
    pub color: [u8; 4],
}

impl Default for OutlineLayer {
    fn default() -> Self {
        OutlineLayer {
            width: 4.0,
            color: [0, 0, 0, 255],
        }
    }
}

/// Horizontal alignment of telop lines within the text block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextAlign {
    Left,
    #[default]
    Center,
    Right,
}

/// Per-character telop animation kinds (Phase 5). Whole-clip
/// entrance presets (pop/slide/bounce…) are plain keyframes and
/// need no model field; these need the renderer to produce a frame
/// sequence, so they live on the clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextAnimKind {
    #[default]
    None,
    /// Characters appear one by one (タイプライター).
    Typewriter,
    /// Characters fade in one by one.
    CharFade,
    /// Characters drop in with a bounce, staggered.
    CharBounce,
    /// Continuous sine wave over the whole clip (loops).
    Wave,
}

/// Per-character animation settings. `duration` is the length of
/// one character's animation (for Wave: the loop period);
/// `stagger` is the delay between neighbouring characters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextAnimation {
    pub kind: TextAnimKind,
    pub duration: f64,
    pub stagger: f64,
}

impl Default for TextAnimation {
    fn default() -> Self {
        TextAnimation {
            kind: TextAnimKind::None,
            duration: 0.5,
            stagger: 0.05,
        }
    }
}

impl TextAnimation {
    /// Total length of the entrance animation for `chars`
    /// characters (Wave loops forever and reports its period).
    pub fn total_duration(&self, chars: usize) -> f64 {
        match self.kind {
            TextAnimKind::None => 0.0,
            TextAnimKind::Wave => self.duration.max(0.1),
            _ => self.duration.max(0.01) + self.stagger.max(0.0) * chars.saturating_sub(1) as f64,
        }
    }
}

fn default_font_weight() -> u16 {
    400
}

fn default_line_spacing() -> f64 {
    1.4
}

fn default_bg_padding() -> f64 {
    12.0
}

/// Text (telop) clip properties. Colours are RGBA bytes.
///
/// Phase 5 replaced the drawtext renderer with an in-process one;
/// the style fields grew accordingly (font family/weight, tracking,
/// gradient fill, multi-layer outlines, shadow, rounded background,
/// vertical writing, per-character animation). Every new field is
/// `#[serde(default)]`, and a legacy `outline_enabled: true` with no
/// `outlines` migrates to a single black outline layer (see
/// [`TextProps::effective_outlines`]), so older projects keep their
/// look. Ruby is written inline in `text` as `｜漢字《かんじ》`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextProps {
    pub text: String,
    /// Font size in project-resolution pixels.
    pub font_size: f64,
    /// Fill colour (gradient top colour when `gradient_color` set).
    pub color: [u8; 4],
    /// Legacy (pre-Phase-5) background switch.
    pub bg_enabled: bool,
    pub bg_color: [u8; 4],
    /// Legacy (pre-Phase-5) single black outline switch. Kept for
    /// project compatibility; new UI writes `outlines` instead.
    pub outline_enabled: bool,
    /// Font family name; empty = automatic Japanese font.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub font_family: String,
    /// Font weight 100..=900 (400 regular, 700 bold).
    #[serde(default = "default_font_weight")]
    pub font_weight: u16,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    /// Extra advance per character, pixels (字間). May be negative.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub tracking: f64,
    /// Line height as a multiple of the font size (行間).
    #[serde(default = "default_line_spacing")]
    pub line_spacing: f64,
    #[serde(default)]
    pub align: TextAlign,
    /// Vertical writing (縦書き, columns right to left).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vertical: bool,
    /// Vertical gradient bottom colour; `None` = solid fill.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gradient_color: Option<[u8; 4]>,
    /// Outline layers, innermost first (max 3 in the UI).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outlines: Vec<OutlineLayer>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shadow_enabled: bool,
    #[serde(default = "default_shadow_color")]
    pub shadow_color: [u8; 4],
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub shadow_offset_x: f64,
    #[serde(default = "default_shadow_offset_y")]
    pub shadow_offset_y: f64,
    /// Shadow blur radius in pixels.
    #[serde(default = "default_shadow_blur")]
    pub shadow_blur: f64,
    /// Background box padding in pixels.
    #[serde(default = "default_bg_padding")]
    pub bg_padding: f64,
    /// Background box corner radius in pixels.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub bg_radius: f64,
    #[serde(default)]
    pub animation: TextAnimation,
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

fn default_shadow_color() -> [u8; 4] {
    [0, 0, 0, 160]
}

fn default_shadow_offset_y() -> f64 {
    4.0
}

fn default_shadow_blur() -> f64 {
    6.0
}

impl Default for TextProps {
    fn default() -> Self {
        TextProps {
            text: String::new(),
            font_size: 48.0,
            color: [255, 255, 255, 255],
            bg_enabled: false,
            bg_color: [0, 0, 0, 255],
            outline_enabled: false,
            font_family: String::new(),
            font_weight: default_font_weight(),
            italic: false,
            tracking: 0.0,
            line_spacing: default_line_spacing(),
            align: TextAlign::Center,
            vertical: false,
            gradient_color: None,
            outlines: Vec::new(),
            shadow_enabled: false,
            shadow_color: default_shadow_color(),
            shadow_offset_x: 0.0,
            shadow_offset_y: default_shadow_offset_y(),
            shadow_blur: default_shadow_blur(),
            bg_padding: default_bg_padding(),
            bg_radius: 0.0,
            animation: TextAnimation::default(),
        }
    }
}

impl TextProps {
    pub fn new(text: impl Into<String>) -> Self {
        TextProps {
            text: text.into(),
            ..TextProps::default()
        }
    }

    /// Outline layers actually drawn: the explicit list, or the
    /// legacy single black outline (width ≈ font_size/16, matching
    /// the old drawtext border) when only `outline_enabled` is set.
    pub fn effective_outlines(&self) -> Vec<OutlineLayer> {
        if !self.outlines.is_empty() {
            return self.outlines.clone();
        }
        if self.outline_enabled {
            return vec![OutlineLayer {
                width: (self.font_size / 16.0).max(1.0),
                color: [0, 0, 0, 255],
            }];
        }
        Vec::new()
    }

    /// Total outline width (sum of layers), for block padding.
    pub fn total_outline_width(&self) -> f64 {
        self.effective_outlines()
            .iter()
            .map(|l| l.width.max(0.0))
            .sum()
    }

    /// The style-only copy used by presets/style files: same style,
    /// empty text and no animation.
    pub fn style_template(&self) -> TextProps {
        TextProps {
            text: String::new(),
            animation: TextAnimation::default(),
            ..self.clone()
        }
    }
}

/// Built-in telop style presets for the UI's preset picker:
/// `(display name, template)`. The template's `text` is empty; the
/// caller keeps the clip's current text and adopts the style fields.
/// Font sizes are for a 1080p canvas — scale by `height / 1080` for
/// other project sizes.
pub fn text_presets() -> Vec<(&'static str, TextProps)> {
    let base = TextProps::default();
    let black = [0, 0, 0, 255];
    vec![
        (
            "白文字・黒縁取り",
            TextProps {
                font_size: 64.0,
                color: [255, 255, 255, 255],
                font_weight: 700,
                outlines: vec![OutlineLayer {
                    width: 6.0,
                    color: black,
                }],
                ..base.clone()
            },
        ),
        (
            "黄文字・黒縁取り",
            TextProps {
                font_size: 64.0,
                color: [255, 235, 59, 255],
                font_weight: 700,
                outlines: vec![OutlineLayer {
                    width: 6.0,
                    color: black,
                }],
                ..base.clone()
            },
        ),
        (
            "二重縁取り",
            TextProps {
                font_size: 72.0,
                color: [255, 255, 255, 255],
                font_weight: 700,
                outlines: vec![
                    OutlineLayer {
                        width: 5.0,
                        color: [30, 30, 30, 255],
                    },
                    OutlineLayer {
                        width: 7.0,
                        color: [255, 170, 0, 255],
                    },
                ],
                ..base.clone()
            },
        ),
        (
            "グラデーション",
            TextProps {
                font_size: 80.0,
                color: [255, 240, 160, 255],
                gradient_color: Some([255, 120, 40, 255]),
                font_weight: 700,
                outlines: vec![OutlineLayer {
                    width: 6.0,
                    color: [90, 30, 0, 255],
                }],
                shadow_enabled: true,
                ..base.clone()
            },
        ),
        (
            "黒帯・白文字",
            TextProps {
                font_size: 56.0,
                color: [255, 255, 255, 255],
                bg_enabled: true,
                bg_color: [0, 0, 0, 200],
                bg_padding: 16.0,
                bg_radius: 8.0,
                ..base.clone()
            },
        ),
        (
            "大見出し",
            TextProps {
                font_size: 120.0,
                color: [255, 255, 255, 255],
                font_weight: 700,
                outlines: vec![OutlineLayer {
                    width: 9.0,
                    color: black,
                }],
                shadow_enabled: true,
                shadow_offset_y: 6.0,
                shadow_blur: 10.0,
                ..base
            },
        ),
    ]
}

/// What a clip shows: a piece of imported media, or generated text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClipKind {
    Media(MediaId),
    Text(TextProps),
}

/// Pixel crop amounts (project-resolution pixels trimmed off each
/// edge before the transform is applied).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Crop {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

/// Per-clip picture effects. Defaults are the identity (no change);
/// see [`Effects::is_identity`]. `lift` / `gamma` / `gain` are RGB
/// offsets in the Lumetri-wheel sense (0 = neutral, clamped to
/// -1..1). `temperature` is a Kelvin-style correction amount
/// (0 = off, -2000..2000).
/// Chroma-key (green-screen) settings (Phase 5).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChromaKey {
    pub enabled: bool,
    /// Key colour (RGB).
    pub color: [u8; 3],
    /// Similarity threshold 0.01..=1.0 (ffmpeg `chromakey`).
    pub similarity: f64,
    /// Edge blend 0.0..=1.0.
    pub blend: f64,
    /// Run `despill` after keying to remove colour spill.
    pub despill: bool,
}

impl Default for ChromaKey {
    fn default() -> Self {
        ChromaKey {
            enabled: false,
            color: [0, 255, 0],
            similarity: 0.1,
            blend: 0.1,
            despill: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    pub brightness: f64,
    pub contrast: f64,
    pub saturation: f64,
    pub temperature: f64,
    pub tint: f64,
    pub lift: [f64; 3],
    pub gamma: [f64; 3],
    pub gain: [f64; 3],
    pub blur: f64,
    pub sharpen: f64,
    pub flip_h: bool,
    pub flip_v: bool,
    pub crop: Crop,
    /// Chroma key (Phase 5).
    #[serde(default)]
    pub chroma: ChromaKey,
    /// LUT selection: empty = none, `builtin:<id>` for a bundled
    /// LUT, otherwise a path to a `.cube` file.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lut: String,
    /// LUT blend amount 0.0..=1.0.
    #[serde(default = "default_one")]
    pub lut_intensity: f64,
    /// Vignette amount 0.0 (off) .. 1.0 (strong).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub vignette: f64,
    /// Film grain strength 0.0 (off) .. 100.0.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub grain: f64,
    /// Mosaic block size in project pixels (0 = off).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub mosaic: f64,
    /// RGB channel shift in project pixels (0 = off).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub rgb_shift: f64,
    /// Fisheye / lens distortion -1.0..=1.0 (0 = off).
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub fisheye: f64,
}

impl Default for Effects {
    fn default() -> Self {
        Effects {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            temperature: 0.0,
            tint: 0.0,
            lift: [0.0; 3],
            gamma: [0.0; 3],
            gain: [0.0; 3],
            blur: 0.0,
            sharpen: 0.0,
            flip_h: false,
            flip_v: false,
            crop: Crop::default(),
            chroma: ChromaKey::default(),
            lut: String::new(),
            lut_intensity: 1.0,
            vignette: 0.0,
            grain: 0.0,
            mosaic: 0.0,
            rgb_shift: 0.0,
            fisheye: 0.0,
        }
    }
}

impl Effects {
    /// True when every parameter is at its neutral default, so the
    /// render graph can skip the effect chain entirely.
    pub fn is_identity(&self) -> bool {
        let d = Effects::default();
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-9;
        let close3 = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b.iter()).all(|(x, y)| close(*x, *y));
        close(self.brightness, d.brightness)
            && close(self.contrast, d.contrast)
            && close(self.saturation, d.saturation)
            && close(self.temperature, d.temperature)
            && close(self.tint, d.tint)
            && close3(self.lift, d.lift)
            && close3(self.gamma, d.gamma)
            && close3(self.gain, d.gain)
            && close(self.blur, d.blur)
            && close(self.sharpen, d.sharpen)
            && !self.flip_h
            && !self.flip_v
            && close(self.crop.left, 0.0)
            && close(self.crop.top, 0.0)
            && close(self.crop.right, 0.0)
            && close(self.crop.bottom, 0.0)
            && !self.chroma.enabled
            && self.lut.is_empty()
            && close(self.vignette, 0.0)
            && close(self.grain, 0.0)
            && close(self.mosaic, 0.0)
            && close(self.rgb_shift, 0.0)
            && close(self.fisheye, 0.0)
    }

    /// Returns a copy with every parameter clamped to its valid range
    /// (non-finite values fall back to the identity default).
    pub fn clamped(&self) -> Effects {
        fn clamp_or(v: f64, lo: f64, hi: f64, fallback: f64) -> f64 {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                fallback
            }
        }
        let clamp3 = |a: [f64; 3]| {
            [
                clamp_or(a[0], -1.0, 1.0, 0.0),
                clamp_or(a[1], -1.0, 1.0, 0.0),
                clamp_or(a[2], -1.0, 1.0, 0.0),
            ]
        };
        Effects {
            brightness: clamp_or(self.brightness, -1.0, 1.0, 0.0),
            contrast: clamp_or(self.contrast, 0.0, 2.0, 1.0),
            saturation: clamp_or(self.saturation, 0.0, 3.0, 1.0),
            temperature: clamp_or(self.temperature, -2000.0, 2000.0, 0.0),
            tint: clamp_or(self.tint, -100.0, 100.0, 0.0),
            lift: clamp3(self.lift),
            gamma: clamp3(self.gamma),
            gain: clamp3(self.gain),
            blur: clamp_or(self.blur, 0.0, 50.0, 0.0),
            sharpen: clamp_or(self.sharpen, 0.0, 3.0, 0.0),
            flip_h: self.flip_h,
            flip_v: self.flip_v,
            crop: Crop {
                left: clamp_or(self.crop.left, 0.0, f64::MAX, 0.0),
                top: clamp_or(self.crop.top, 0.0, f64::MAX, 0.0),
                right: clamp_or(self.crop.right, 0.0, f64::MAX, 0.0),
                bottom: clamp_or(self.crop.bottom, 0.0, f64::MAX, 0.0),
            },
            chroma: ChromaKey {
                enabled: self.chroma.enabled,
                color: self.chroma.color,
                similarity: clamp_or(self.chroma.similarity, 0.01, 1.0, 0.1),
                blend: clamp_or(self.chroma.blend, 0.0, 1.0, 0.1),
                despill: self.chroma.despill,
            },
            lut: self.lut.clone(),
            lut_intensity: clamp_or(self.lut_intensity, 0.0, 1.0, 1.0),
            vignette: clamp_or(self.vignette, 0.0, 1.0, 0.0),
            grain: clamp_or(self.grain, 0.0, 100.0, 0.0),
            mosaic: clamp_or(self.mosaic, 0.0, 200.0, 0.0),
            rgb_shift: clamp_or(self.rgb_shift, 0.0, 100.0, 0.0),
            fisheye: clamp_or(self.fisheye, -1.0, 1.0, 0.0),
        }
    }
}

/// One placed clip on a track.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Clip {
    pub id: ClipId,
    pub kind: ClipKind,
    /// Start position on the timeline, in seconds.
    pub timeline_start: f64,
    /// In-point inside the source media, in seconds. Always 0 for
    /// text clips.
    pub source_in: f64,
    /// Length on the timeline, in seconds. The source span covered is
    /// `duration * speed` (see [`Clip::source_duration`]).
    pub duration: f64,
    /// Static linear gain, 1.0 = unity. Volume keyframes override it
    /// over time (see [`Clip::volume_at`]).
    pub volume: f64,
    /// Static picture placement; keyframes override it over time
    /// (see [`Clip::transform_at`]). The pre-Phase-2 flat `opacity`
    /// field lives here now as `transform.opacity`.
    pub transform: Transform,
    pub keyframes: Keyframes,
    pub effects: Effects,
    /// Playback speed multiplier ([`MIN_SPEED`]..=[`MAX_SPEED`]).
    /// Always 1.0 for text clips.
    pub speed: f64,
    /// Audio fade-in length in timeline seconds (0 = none).
    pub audio_fade_in: f64,
    /// Audio fade-out length in timeline seconds (0 = none).
    pub audio_fade_out: f64,
    /// Reverse playback (Phase 5): the source span plays backwards.
    /// The whole span is buffered by ffmpeg's `reverse`, so very
    /// long clips use a lot of memory (the UI warns past 30 s).
    pub reverse: bool,
    /// Freeze frame (Phase 5): when set, the clip shows the single
    /// source frame at this source time for its whole duration
    /// (audio is silent) and the duration trims freely.
    pub freeze_at: Option<f64>,
}

/// Deserialisation accepts both the current shape and the v0.2.0
/// shape (`media_id` + flat `opacity`, no Phase 2 fields).
impl<'de> Deserialize<'de> for Clip {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct ClipDe {
            id: ClipId,
            #[serde(default)]
            kind: Option<ClipKind>,
            /// Legacy (v0.2.0) flat media reference.
            #[serde(default)]
            media_id: Option<MediaId>,
            timeline_start: f64,
            #[serde(default)]
            source_in: f64,
            duration: f64,
            #[serde(default = "default_one")]
            volume: f64,
            /// Legacy (v0.2.0) flat opacity.
            #[serde(default)]
            opacity: Option<f64>,
            #[serde(default)]
            transform: Option<Transform>,
            #[serde(default)]
            keyframes: Keyframes,
            #[serde(default)]
            effects: Effects,
            #[serde(default = "default_one")]
            speed: f64,
            #[serde(default)]
            audio_fade_in: f64,
            #[serde(default)]
            audio_fade_out: f64,
            #[serde(default)]
            reverse: bool,
            #[serde(default)]
            freeze_at: Option<f64>,
        }

        let de = ClipDe::deserialize(deserializer)?;
        let kind = match (de.kind, de.media_id) {
            (Some(kind), _) => kind,
            (None, Some(media_id)) => ClipKind::Media(media_id),
            (None, None) => {
                return Err(serde::de::Error::custom(
                    "clip has neither `kind` nor legacy `media_id`",
                ))
            }
        };
        let transform = de.transform.unwrap_or(Transform {
            opacity: de.opacity.unwrap_or(1.0),
            ..Transform::default()
        });
        Ok(Clip {
            id: de.id,
            kind,
            timeline_start: de.timeline_start,
            source_in: de.source_in,
            duration: de.duration,
            volume: de.volume,
            transform,
            keyframes: de.keyframes,
            effects: de.effects,
            speed: de.speed,
            audio_fade_in: de.audio_fade_in,
            audio_fade_out: de.audio_fade_out,
            reverse: de.reverse,
            freeze_at: de.freeze_at,
        })
    }
}

impl Clip {
    /// A media clip with Phase 2 defaults (identity transform/effects,
    /// speed 1.0, no keyframes or fades).
    pub fn new_media(
        id: ClipId,
        media_id: MediaId,
        timeline_start: f64,
        source_in: f64,
        duration: f64,
    ) -> Self {
        Clip {
            id,
            kind: ClipKind::Media(media_id),
            timeline_start,
            source_in,
            duration,
            volume: 1.0,
            transform: Transform::default(),
            keyframes: Keyframes::default(),
            effects: Effects::default(),
            speed: 1.0,
            audio_fade_in: 0.0,
            audio_fade_out: 0.0,
            reverse: false,
            freeze_at: None,
        }
    }

    /// A text clip: `source_in` is 0, `duration` is the display
    /// length, and `speed` is fixed at 1.0.
    pub fn new_text(id: ClipId, timeline_start: f64, duration: f64, props: TextProps) -> Self {
        Clip {
            id,
            kind: ClipKind::Text(props),
            timeline_start,
            source_in: 0.0,
            duration,
            volume: 1.0,
            transform: Transform::default(),
            keyframes: Keyframes::default(),
            effects: Effects::default(),
            speed: 1.0,
            audio_fade_in: 0.0,
            audio_fade_out: 0.0,
            reverse: false,
            freeze_at: None,
        }
    }

    /// The referenced media, or `None` for a text clip.
    pub fn media_id(&self) -> Option<MediaId> {
        match self.kind {
            ClipKind::Media(id) => Some(id),
            ClipKind::Text(_) => None,
        }
    }

    pub fn is_text(&self) -> bool {
        matches!(self.kind, ClipKind::Text(_))
    }

    pub fn text_props(&self) -> Option<&TextProps> {
        match &self.kind {
            ClipKind::Text(props) => Some(props),
            ClipKind::Media(_) => None,
        }
    }

    pub fn timeline_end(&self) -> f64 {
        self.timeline_start + self.duration
    }

    /// Playback speed at clip-relative time `rel`: the speed-ramp
    /// keyframes when present, else the static `speed`. Clamped to
    /// the valid range so the source mapping stays monotonic.
    pub fn speed_at_rel(&self, rel: f64) -> f64 {
        eval_keyframes(&self.keyframes.speed, rel, self.speed).clamp(MIN_SPEED, MAX_SPEED)
    }

    /// True when a speed ramp (speed keyframes) is present.
    pub fn has_speed_ramp(&self) -> bool {
        !self.keyframes.speed.is_empty()
    }

    /// Source seconds consumed from the clip head to clip-relative
    /// time `rel`: the integral of the speed curve. Without a ramp
    /// this is `rel * speed`. With a ramp it is numeric integration
    /// (Simpson, split at keyframe times) — deterministic and exact
    /// enough that editor mapping and graph segmentation agree.
    pub fn source_offset_at_rel(&self, rel: f64) -> f64 {
        let rel = rel.clamp(0.0, self.duration);
        if !self.has_speed_ramp() {
            return rel * self.speed;
        }
        // Segment boundaries: 0, keyframe times inside (0, rel), rel.
        let mut points: Vec<f64> = vec![0.0];
        for k in &self.keyframes.speed {
            if k.t > 0.0 && k.t < rel {
                points.push(k.t);
            }
        }
        points.push(rel);
        let mut total = 0.0;
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if b - a <= EPS {
                continue;
            }
            // Simpson with 16 subdivisions per keyframe segment.
            let n = 16usize;
            let h = (b - a) / n as f64;
            let mut sum = self.speed_at_rel(a) + self.speed_at_rel(b);
            for i in 1..n {
                let w = if i % 2 == 1 { 4.0 } else { 2.0 };
                sum += w * self.speed_at_rel(a + h * i as f64);
            }
            total += sum * h / 3.0;
        }
        total
    }

    /// Like [`Clip::source_offset_at_rel`] but extrapolates linearly
    /// outside the clip (transition handles): before the head at the
    /// head speed, past the tail at the tail speed. The render graph
    /// uses this to find source times for transition windows.
    pub fn source_offset_extrapolated(&self, rel: f64) -> f64 {
        if rel < 0.0 {
            rel * self.speed_at_rel(0.0)
        } else if rel > self.duration {
            self.source_offset_at_rel(self.duration)
                + (rel - self.duration) * self.speed_at_rel(self.duration)
        } else {
            self.source_offset_at_rel(rel)
        }
    }

    /// Inverse of [`Clip::source_offset_at_rel`]: the clip-relative
    /// time at which `offset` source seconds have been consumed
    /// (binary search on the monotonic integral).
    pub fn rel_at_source_offset(&self, offset: f64) -> f64 {
        if !self.has_speed_ramp() {
            return (offset / self.speed).clamp(0.0, self.duration);
        }
        let total = self.source_offset_at_rel(self.duration);
        if offset <= 0.0 {
            return 0.0;
        }
        if offset >= total {
            return self.duration;
        }
        let (mut lo, mut hi) = (0.0, self.duration);
        for _ in 0..48 {
            let mid = (lo + hi) / 2.0;
            if self.source_offset_at_rel(mid) < offset {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo + hi) / 2.0
    }

    /// Source seconds covered by this clip: the integral of the
    /// speed curve over its duration (`duration * speed` without a
    /// ramp). Freeze clips cover no source span.
    pub fn source_duration(&self) -> f64 {
        if self.freeze_at.is_some() {
            return 0.0;
        }
        self.source_offset_at_rel(self.duration)
    }

    pub fn source_out(&self) -> f64 {
        self.source_in + self.source_duration()
    }

    /// Whether timeline time `t` falls inside this clip.
    pub fn contains(&self, t: f64) -> bool {
        t >= self.timeline_start - EPS && t < self.timeline_end() - EPS
    }

    /// Clip-relative time (0 = clip start) for timeline time `t`.
    pub fn rel_time(&self, t: f64) -> f64 {
        t - self.timeline_start
    }

    /// Source time corresponding to timeline time `t`, honouring the
    /// speed curve (and reverse playback: the span plays backwards
    /// from `source_out`). Freeze clips always report the frozen
    /// source time.
    pub fn source_time_at(&self, t: f64) -> f64 {
        if let Some(freeze) = self.freeze_at {
            return freeze;
        }
        let offset = self.source_offset_at_rel(self.rel_time(t));
        if self.reverse {
            self.source_out() - offset
        } else {
            self.source_in + offset
        }
    }

    /// The transform at timeline time `t` with keyframes applied.
    pub fn transform_at(&self, timeline_t: f64) -> Transform {
        let rel = self.rel_time(timeline_t);
        let k = &self.keyframes;
        let s = &self.transform;
        Transform {
            x: eval_keyframes(&k.pos_x, rel, s.x),
            y: eval_keyframes(&k.pos_y, rel, s.y),
            scale: eval_keyframes(&k.scale, rel, s.scale),
            rotation_deg: eval_keyframes(&k.rotation, rel, s.rotation_deg),
            opacity: eval_keyframes(&k.opacity, rel, s.opacity),
        }
    }

    /// The clip volume at timeline time `t` with keyframes applied
    /// (audio fades and track volume are separate multipliers; see
    /// [`Clip::fade_gain_at`]).
    pub fn volume_at(&self, timeline_t: f64) -> f64 {
        eval_keyframes(
            &self.keyframes.volume,
            self.rel_time(timeline_t),
            self.volume,
        )
    }

    /// Linear audio fade multiplier (0..1) at timeline time `t`:
    /// ramps up over `audio_fade_in` seconds from the clip head and
    /// down over `audio_fade_out` seconds before the clip tail.
    pub fn fade_gain_at(&self, timeline_t: f64) -> f64 {
        let rel = self.rel_time(timeline_t).clamp(0.0, self.duration);
        let mut gain = 1.0;
        if self.audio_fade_in > EPS && rel < self.audio_fade_in {
            gain *= rel / self.audio_fade_in;
        }
        let remaining = self.duration - rel;
        if self.audio_fade_out > EPS && remaining < self.audio_fade_out {
            gain *= remaining / self.audio_fade_out;
        }
        gain.clamp(0.0, 1.0)
    }

    /// Interval overlap test against another clip on the same track.
    /// Touching at a boundary is not an overlap.
    pub fn overlaps(&self, other: &Clip) -> bool {
        self.timeline_start < other.timeline_end() - EPS
            && other.timeline_start < self.timeline_end() - EPS
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    pub kind: TrackKind,
    pub name: String,
    /// Clips are kept sorted by `timeline_start` and never overlap.
    pub clips: Vec<Clip>,
    pub locked: bool,
    pub muted: bool,
    pub hidden: bool,
    /// Track volume (linear gain, 0..=[`MAX_TRACK_VOLUME`]).
    #[serde(default = "default_one")]
    pub volume: f64,
    /// Stereo pan, -1.0 (left) .. 1.0 (right).
    #[serde(default)]
    pub pan: f64,
    /// When any track of a kind is soloed, non-solo tracks of that
    /// kind evaluate to nothing.
    #[serde(default)]
    pub solo: bool,
}

impl Track {
    pub fn clip(&self, id: ClipId) -> Option<&Clip> {
        self.clips.iter().find(|c| c.id == id)
    }

    pub fn clip_mut(&mut self, id: ClipId) -> Option<&mut Clip> {
        self.clips.iter_mut().find(|c| c.id == id)
    }

    pub fn clip_index(&self, id: ClipId) -> Option<usize> {
        self.clips.iter().position(|c| c.id == id)
    }

    /// The clip visible at timeline time `t`, if any.
    pub fn clip_at(&self, t: f64) -> Option<&Clip> {
        self.clips.iter().find(|c| c.contains(t))
    }

    /// End of the last clip on this track (0.0 when empty).
    pub fn end(&self) -> f64 {
        self.clips
            .iter()
            .map(|c| c.timeline_end())
            .fold(0.0, f64::max)
    }

    /// Whether `candidate` would overlap an existing clip (optionally
    /// ignoring one clip, e.g. the clip being moved).
    pub fn would_overlap(&self, candidate: &Clip, ignore: Option<ClipId>) -> bool {
        self.clips
            .iter()
            .filter(|c| Some(c.id) != ignore)
            .any(|c| c.overlaps(candidate))
    }

    pub fn sort_clips(&mut self) {
        self.clips
            .sort_by(|a, b| a.timeline_start.partial_cmp(&b.timeline_start).unwrap());
    }

    /// The two clips adjacent at cut point `cut_time` (one ending
    /// there, one starting there), if both exist.
    pub fn adjacent_pair_at(&self, cut_time: f64) -> Option<(&Clip, &Clip)> {
        let left = self
            .clips
            .iter()
            .find(|c| (c.timeline_end() - cut_time).abs() <= EPS)?;
        let right = self
            .clips
            .iter()
            .find(|c| (c.timeline_start - cut_time).abs() <= EPS)?;
        Some((left, right))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TransitionKind {
    #[default]
    Dissolve,
    FadeBlack,
    WipeLeft,
    WipeRight,
}

/// A transition centred on the cut between two adjacent clips on one
/// track. The active window is
/// `[cut_time - duration/2, cut_time + duration/2)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transition {
    pub id: TransitionId,
    pub track_id: TrackId,
    pub cut_time: f64,
    pub duration: f64,
    #[serde(default)]
    pub kind: TransitionKind,
}

impl Transition {
    /// Active window `(start, end)` on the timeline.
    pub fn window(&self) -> (f64, f64) {
        let half = self.duration / 2.0;
        (self.cut_time - half, self.cut_time + half)
    }

    pub fn is_active_at(&self, t: f64) -> bool {
        if self.duration <= EPS {
            return false;
        }
        let (start, end) = self.window();
        t >= start - EPS && t < end - EPS
    }

    /// Transition progress 0.0 (fully outgoing clip) .. 1.0 (fully
    /// incoming clip) at timeline time `t`, or `None` when the
    /// transition is not active there.
    pub fn progress_at(&self, t: f64) -> Option<f64> {
        if !self.is_active_at(t) {
            return None;
        }
        let (start, _) = self.window();
        Some(((t - start) / self.duration).clamp(0.0, 1.0))
    }
}

/// A named timeline marker. Project markers are kept sorted by `t`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub t: f64,
    pub name: String,
    #[serde(default = "default_marker_color")]
    pub color: [u8; 4],
}

impl Marker {
    pub fn new(t: f64, name: impl Into<String>) -> Self {
        Marker {
            t,
            name: name.into(),
            color: default_marker_color(),
        }
    }
}

/// One analysed position of a motion track.
///
/// `t` is a *timeline* time in seconds. `x` / `y` are the tracked
/// point (one-point tracking) or the midpoint of the two tracked
/// points (two-point tracking), in project-resolution pixels from
/// the canvas centre — the same coordinate system as
/// [`Transform::x`] / [`Transform::y`], so a sample can be written
/// straight into a clip's `pos_x` / `pos_y` keyframes.
///
/// `scale` and `rotation_deg` are *relative to the analysis start*
/// (`1.0` / `0.0` at [`MotionTrack::start_time`]); they are only
/// meaningful for two-point tracks and stay `1.0` / `0.0` for
/// one-point tracks. `rotation_deg` is clockwise (screen
/// coordinates, y down) and is unwrapped across frames, so a
/// subject that keeps turning can accumulate past ±180°.
/// `confidence` is the template-match score, 0.0..=1.0; low values
/// mean the position that frame is a velocity prediction rather
/// than a real match (occlusion, motion blur, …).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackingSample {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    pub scale: f64,
    pub rotation_deg: f64,
    pub confidence: f64,
}

impl Default for TrackingSample {
    fn default() -> Self {
        TrackingSample {
            t: 0.0,
            x: 0.0,
            y: 0.0,
            scale: 1.0,
            rotation_deg: 0.0,
            confidence: 0.0,
        }
    }
}

/// A motion track: one or two points followed through a source
/// clip's picture, analysed by ves-media and stored here so the
/// result survives save/load and can be re-applied to other clips.
///
/// `points` holds the tracked point(s) at `start_time`, in
/// canvas-centre-origin project pixels (the coordinates the user
/// clicked). `template_size` is the side of the square template
/// patch and `search_range` the per-frame search radius, both in
/// canvas (project) pixels. `samples` is sorted by `t` and covers
/// the analysed span of the source clip; the sample at (or nearest)
/// `start_time` has `scale == 1.0` and `rotation_deg == 0.0`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MotionTrack {
    /// Allocated from [`Project::alloc_id`] like every other id.
    pub id: u64,
    /// The clip whose picture was analysed.
    pub source_clip_id: ClipId,
    /// One point (position only) or two points (position + scale +
    /// rotation), canvas-centre-origin project pixels at
    /// `start_time`.
    pub points: Vec<[f64; 2]>,
    /// Template patch side length, canvas pixels.
    pub template_size: f64,
    /// Per-frame search radius around the predicted position,
    /// canvas pixels.
    pub search_range: f64,
    /// Timeline time the analysis started from (the points above
    /// were picked at this time; scale/rotation are relative to
    /// it).
    pub start_time: f64,
    /// Analysed samples, sorted by `t` (timeline seconds).
    #[serde(default)]
    pub samples: Vec<TrackingSample>,
}

impl MotionTrack {
    /// True for a two-point track (scale/rotation are meaningful).
    pub fn is_two_point(&self) -> bool {
        self.points.len() >= 2
    }

    /// `(first, last)` sample times, or `None` when there are no
    /// samples yet.
    pub fn time_range(&self) -> Option<(f64, f64)> {
        match (self.samples.first(), self.samples.last()) {
            (Some(first), Some(last)) => Some((first.t, last.t)),
            _ => None,
        }
    }

    /// The track interpolated at timeline time `t` (linear between
    /// samples, clamped to the ends). `None` when there are no
    /// samples. For drawing the path / previewing where an applied
    /// clip would sit; keyframe application uses the raw samples.
    pub fn sample_at(&self, t: f64) -> Option<TrackingSample> {
        let first = self.samples.first()?;
        if t <= first.t {
            return Some(*first);
        }
        let last = self.samples.last().unwrap();
        if t >= last.t {
            return Some(*last);
        }
        let index = self.samples.partition_point(|s| s.t <= t) - 1;
        let a = &self.samples[index];
        let b = &self.samples[index + 1];
        let span = b.t - a.t;
        if span <= EPS {
            return Some(*b);
        }
        let u = ((t - a.t) / span).clamp(0.0, 1.0);
        Some(TrackingSample {
            t,
            x: a.x + (b.x - a.x) * u,
            y: a.y + (b.y - a.y) * u,
            scale: a.scale + (b.scale - a.scale) * u,
            rotation_deg: a.rotation_deg + (b.rotation_deg - a.rotation_deg) * u,
            confidence: a.confidence.min(b.confidence),
        })
    }
}

/// Similarity transform between two point pairs: returns
/// `(midpoint_of_current, scale_ratio, rotation_deg)` where
/// `scale_ratio` is `|current[1]-current[0]| / |initial[1]-initial[0]|`
/// and `rotation_deg` is the clockwise (y-down screen coordinates)
/// angle from the initial pair's direction to the current pair's,
/// normalised to (-180, 180].
///
/// A degenerate initial pair (both points identical) yields
/// `scale_ratio == 1.0` and `rotation_deg == 0.0` rather than NaN;
/// a degenerate current pair yields `scale_ratio == 0.0`.
pub fn two_point_transform(initial: [[f64; 2]; 2], current: [[f64; 2]; 2]) -> ([f64; 2], f64, f64) {
    let midpoint = [
        (current[0][0] + current[1][0]) / 2.0,
        (current[0][1] + current[1][1]) / 2.0,
    ];
    let iv = [initial[1][0] - initial[0][0], initial[1][1] - initial[0][1]];
    let cv = [current[1][0] - current[0][0], current[1][1] - current[0][1]];
    let ilen = iv[0].hypot(iv[1]);
    let clen = cv[0].hypot(cv[1]);
    if ilen <= EPS {
        return (midpoint, 1.0, 0.0);
    }
    let scale = clen / ilen;
    if clen <= EPS {
        return (midpoint, scale, 0.0);
    }
    // atan2 in y-down coordinates increases clockwise on screen,
    // matching Transform::rotation_deg.
    let mut deg = (cv[1].atan2(cv[0]) - iv[1].atan2(iv[0])).to_degrees();
    while deg <= -180.0 {
        deg += 360.0;
    }
    while deg > 180.0 {
        deg -= 360.0;
    }
    (midpoint, scale, deg)
}

/// The whole project. Serialised as-is to `.kirihari` JSON
/// (legacy `.vesproj` files load identically).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub media: Vec<Media>,
    pub tracks: Vec<Track>,
    /// Transitions between adjacent clips (see [`Transition`]).
    #[serde(default)]
    pub transitions: Vec<Transition>,
    /// Timeline markers, sorted by `t`.
    #[serde(default)]
    pub markers: Vec<Marker>,
    /// Motion tracks analysed from source clips (see
    /// [`MotionTrack`]). Empty in project files written before
    /// motion tracking existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub motion_tracks: Vec<MotionTrack>,
    /// Use generated proxies for preview/scrub when available
    /// (export always uses the originals). Defaults to `true`,
    /// including for project files written before Phase 3.
    #[serde(default = "default_true")]
    pub use_proxies: bool,
    /// Next id to hand out. Persisted so ids stay unique across saves.
    pub next_id: u64,
}

impl Project {
    /// A new project with two video tracks (V2 above V1) and two audio
    /// tracks. Track order in `tracks` is compositing order: later video
    /// tracks draw on top of earlier ones.
    pub fn new(name: impl Into<String>, width: u32, height: u32, fps: f64) -> Self {
        let mut project = Project {
            name: name.into(),
            width,
            height,
            fps,
            media: Vec::new(),
            tracks: Vec::new(),
            transitions: Vec::new(),
            markers: Vec::new(),
            motion_tracks: Vec::new(),
            use_proxies: true,
            next_id: 1,
        };
        project.add_track(TrackKind::Video, "V1");
        project.add_track(TrackKind::Video, "V2");
        project.add_track(TrackKind::Audio, "A1");
        project.add_track(TrackKind::Audio, "A2");
        project
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn add_track(&mut self, kind: TrackKind, name: impl Into<String>) -> TrackId {
        let id = TrackId(self.alloc_id());
        self.tracks.push(Track {
            id,
            kind,
            name: name.into(),
            clips: Vec::new(),
            locked: false,
            muted: false,
            hidden: false,
            volume: 1.0,
            pan: 0.0,
            solo: false,
        });
        id
    }

    /// The next automatic track name for `kind`: `V{n}` / `A{n}` where
    /// `n` is one past the largest existing numeric suffix of that
    /// kind (so names never collide after deletions).
    pub fn suggested_track_name(&self, kind: TrackKind) -> String {
        let prefix = match kind {
            TrackKind::Video => 'V',
            TrackKind::Audio => 'A',
        };
        let max_n = self
            .tracks
            .iter()
            .filter(|t| t.kind == kind)
            .filter_map(|t| {
                t.name
                    .strip_prefix(prefix)
                    .and_then(|rest| rest.parse::<u64>().ok())
            })
            .max()
            .unwrap_or(0);
        format!("{prefix}{}", max_n + 1)
    }

    pub fn media(&self, id: MediaId) -> Option<&Media> {
        self.media.iter().find(|m| m.id == id)
    }

    pub fn track(&self, id: TrackId) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }

    pub fn track_mut(&mut self, id: TrackId) -> Option<&mut Track> {
        self.tracks.iter_mut().find(|t| t.id == id)
    }

    /// Finds a clip and the track it sits on.
    pub fn find_clip(&self, clip_id: ClipId) -> Option<(&Track, &Clip)> {
        self.tracks
            .iter()
            .find_map(|t| t.clip(clip_id).map(|c| (t, c)))
    }

    /// Mutable access to a clip wherever it sits (use
    /// [`Project::find_clip`] when the owning track is also needed).
    pub fn clip_mut(&mut self, clip_id: ClipId) -> Option<&mut Clip> {
        self.tracks.iter_mut().find_map(|t| t.clip_mut(clip_id))
    }

    /// Total timeline length: the latest clip end over all tracks.
    pub fn duration(&self) -> f64 {
        self.tracks.iter().map(|t| t.end()).fold(0.0, f64::max)
    }

    /// First track of the given kind, if any.
    pub fn first_track_of_kind(&self, kind: TrackKind) -> Option<&Track> {
        self.tracks.iter().find(|t| t.kind == kind)
    }

    pub fn transition(&self, id: TransitionId) -> Option<&Transition> {
        self.transitions.iter().find(|tr| tr.id == id)
    }

    /// All transitions on one track, in storage order.
    pub fn transitions_on_track(&self, track_id: TrackId) -> Vec<&Transition> {
        self.transitions
            .iter()
            .filter(|tr| tr.track_id == track_id)
            .collect()
    }

    /// The transition on `track_id` active at timeline time `t`
    /// (its window is centred on the cut; see [`Transition::window`]).
    pub fn transition_at(&self, track_id: TrackId, t: f64) -> Option<&Transition> {
        self.transitions
            .iter()
            .find(|tr| tr.track_id == track_id && tr.is_active_at(t))
    }

    pub fn sort_markers(&mut self) {
        self.markers.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap());
    }

    pub fn motion_track(&self, id: u64) -> Option<&MotionTrack> {
        self.motion_tracks.iter().find(|t| t.id == id)
    }

    pub fn motion_track_mut(&mut self, id: u64) -> Option<&mut MotionTrack> {
        self.motion_tracks.iter_mut().find(|t| t.id == id)
    }

    /// Motion tracks analysed from `clip_id`, in storage order.
    pub fn motion_tracks_for_clip(&self, clip_id: ClipId) -> Vec<&MotionTrack> {
        self.motion_tracks
            .iter()
            .filter(|t| t.source_clip_id == clip_id)
            .collect()
    }
}

// ---------------------------------------------------------------------
// Applying a motion track to a clip
// ---------------------------------------------------------------------

/// Default position tolerance for keyframe decimation when applying
/// a motion track: the piecewise-linear keyframe path may deviate
/// from the analysed samples by at most this many canvas pixels
/// (measured at sample times).
pub const TRACKING_DEFAULT_POSITION_TOLERANCE_PX: f64 = 1.0;
/// Default scale tolerance (relative scale units; 0.002 = 0.2%).
pub const TRACKING_DEFAULT_SCALE_TOLERANCE: f64 = 0.002;
/// Default rotation tolerance, degrees.
pub const TRACKING_DEFAULT_ROTATION_TOLERANCE_DEG: f64 = 0.1;
/// Hard cap on keyframes written per property by one apply. The
/// decimation tolerance is relaxed until the cap holds, so the
/// generated ffmpeg expressions stay bounded no matter how long or
/// jittery the analysed span is.
pub const TRACKING_MAX_KEYFRAMES_PER_PROPERTY: usize = 160;

/// Options for [`apply_motion_track_with_options`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackingApplyOptions {
    /// Constant offset added to every applied position, canvas
    /// pixels (e.g. park the telop 80 px above the tracked point).
    pub offset: [f64; 2],
    /// Also write `scale` keyframes (target's static scale × the
    /// track's relative scale). Only meaningful for two-point
    /// tracks; for one-point tracks the relative scale is 1.0 and
    /// this writes a constant.
    pub apply_scale: bool,
    /// Also write `rotation` keyframes (target's static rotation +
    /// the track's relative rotation).
    pub apply_rotation: bool,
    /// Position decimation tolerance, canvas pixels.
    pub position_tolerance_px: f64,
    /// Scale decimation tolerance, relative scale units.
    pub scale_tolerance: f64,
    /// Rotation decimation tolerance, degrees.
    pub rotation_tolerance_deg: f64,
    /// Cap on keyframes written per property.
    pub max_keyframes_per_property: usize,
}

impl Default for TrackingApplyOptions {
    fn default() -> Self {
        TrackingApplyOptions {
            offset: [0.0, 0.0],
            apply_scale: false,
            apply_rotation: false,
            position_tolerance_px: TRACKING_DEFAULT_POSITION_TOLERANCE_PX,
            scale_tolerance: TRACKING_DEFAULT_SCALE_TOLERANCE,
            rotation_tolerance_deg: TRACKING_DEFAULT_ROTATION_TOLERANCE_DEG,
            max_keyframes_per_property: TRACKING_MAX_KEYFRAMES_PER_PROPERTY,
        }
    }
}

/// What [`apply_motion_track`] did, for UI reporting (in particular
/// how many pre-existing keyframes were replaced, so the user is
/// never surprised by lost hand animation).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TrackingApplyReport {
    /// Samples that fell inside the target clip and were applied.
    pub samples_in_range: usize,
    /// Samples outside the target clip's span (ignored).
    pub samples_out_of_range: usize,
    /// Clip-relative span `[first, last]` whose existing keyframes
    /// were replaced. `None` when nothing was applied.
    pub replaced_range: Option<(f64, f64)>,
    /// Keyframes written: `pos_x` and `pos_y` always share the same
    /// times (joint decimation), so `pos_keyframes` counts each of
    /// the two lists.
    pub pos_keyframes: usize,
    pub scale_keyframes: usize,
    pub rotation_keyframes: usize,
    /// Pre-existing keyframes removed inside `replaced_range`, per
    /// property (`replaced_pos` counts pos_x + pos_y together).
    pub replaced_pos: usize,
    pub replaced_scale: usize,
    pub replaced_rotation: usize,
    /// Measured worst deviation of the written keyframe path from
    /// the analysed samples (at sample times, after decimation and
    /// the per-property cap). Position is canvas pixels; scale is
    /// relative units; rotation is degrees. Zero when the property
    /// was not applied.
    pub max_position_error_px: f64,
    pub max_scale_error: f64,
    pub max_rotation_error_deg: f64,
}

impl TrackingApplyReport {
    /// Total keyframes written across all properties.
    pub fn keyframes_written(&self) -> usize {
        self.pos_keyframes * 2 + self.scale_keyframes + self.rotation_keyframes
    }

    /// Total pre-existing keyframes replaced across all properties.
    pub fn keyframes_replaced(&self) -> usize {
        self.replaced_pos + self.replaced_scale + self.replaced_rotation
    }
}

/// Ramer–Douglas–Peucker decimation over `(t, values)` where the
/// error of an interior point is `error(interpolated, actual)`.
/// Returns the kept indices (always including both ends). The
/// piecewise-linear path through the kept points deviates from
/// every input point by at most `tolerance` under `error`, unless
/// the `max_kept` cap forced the tolerance up (see
/// [`decimate_capped`]).
fn rdp_indices<const N: usize>(
    points: &[(f64, [f64; N])],
    tolerance: f64,
    error: &dyn Fn(&[f64; N], &[f64; N]) -> f64,
) -> Vec<usize> {
    let n = points.len();
    if n <= 2 {
        return (0..n).collect();
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    // Explicit stack instead of recursion: a 10-minute 60 fps track
    // is 36k samples and recursion depth would follow the split
    // tree.
    let mut stack = vec![(0usize, n - 1)];
    while let Some((a, b)) = stack.pop() {
        if b <= a + 1 {
            continue;
        }
        let (ta, va) = &points[a];
        let (tb, vb) = &points[b];
        let span = tb - ta;
        let mut worst = tolerance;
        let mut worst_index = None;
        for i in (a + 1)..b {
            let (t, v) = &points[i];
            let u = if span > EPS {
                ((t - ta) / span).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut interp = [0.0; N];
            for k in 0..N {
                interp[k] = va[k] + (vb[k] - va[k]) * u;
            }
            let e = error(&interp, v);
            if e > worst {
                worst = e;
                worst_index = Some(i);
            }
        }
        if let Some(i) = worst_index {
            keep[i] = true;
            stack.push((a, i));
            stack.push((i, b));
        }
    }
    (0..n).filter(|&i| keep[i]).collect()
}

/// [`rdp_indices`] with a hard cap on the kept count: the tolerance
/// is multiplied by 1.6 until the cap holds. Termination is
/// guaranteed because a large enough tolerance keeps only the two
/// endpoints (and `max_kept` is clamped to at least 2).
fn decimate_capped<const N: usize>(
    points: &[(f64, [f64; N])],
    tolerance: f64,
    max_kept: usize,
    error: &dyn Fn(&[f64; N], &[f64; N]) -> f64,
) -> Vec<usize> {
    let max_kept = max_kept.max(2);
    let mut tol = tolerance.max(0.0);
    loop {
        let kept = rdp_indices(points, tol, error);
        if kept.len() <= max_kept || points.len() <= 2 {
            return kept;
        }
        tol = if tol > 0.0 { tol * 1.6 } else { 1e-9 };
        if !tol.is_finite() {
            return vec![0, points.len() - 1];
        }
    }
}

/// Replaces the keyframes of `prop` inside `[range.0, range.1]`
/// (inclusive, within [`EPS`]) with `new` (already sorted), keeping
/// everything outside the range. Returns how many existing
/// keyframes were removed.
fn replace_keyframes_in_range(
    clip: &mut Clip,
    prop: KeyframeProp,
    range: (f64, f64),
    new: Vec<Keyframe>,
) -> usize {
    let list = clip.keyframes.get_mut(prop);
    let before = list.len();
    list.retain(|k| k.t < range.0 - EPS || k.t > range.1 + EPS);
    let removed = before - list.len();
    list.extend(new);
    list.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap_or(std::cmp::Ordering::Equal));
    removed
}

/// Writes a motion track onto `clip` as `pos_x` / `pos_y` (and
/// optionally `scale` / `rotation`) keyframes. See
/// [`apply_motion_track_with_options`] for the full semantics; this
/// is the common case with default tolerances.
pub fn apply_motion_track(
    clip: &mut Clip,
    track: &MotionTrack,
    offset: [f64; 2],
    apply_scale: bool,
    apply_rotation: bool,
) -> TrackingApplyReport {
    apply_motion_track_with_options(
        clip,
        track,
        &TrackingApplyOptions {
            offset,
            apply_scale,
            apply_rotation,
            ..TrackingApplyOptions::default()
        },
    )
}

/// Full form of [`apply_motion_track`].
///
/// Semantics:
/// - Samples are converted to clip-relative times
///   (`sample.t - clip.timeline_start`); samples outside
///   `[0, clip.duration]` are ignored (counted in the report).
/// - Position keyframes are `sample.x/y + options.offset` (canvas
///   pixels). Scale keyframes are the clip's *static*
///   `transform.scale` × the sample's relative scale; rotation
///   keyframes are the static `transform.rotation_deg` + the
///   sample's relative rotation. The static transform itself is
///   not modified.
/// - Existing keyframes of each applied property inside the
///   applied sample span are replaced; keyframes outside the span
///   (and of non-applied properties) are kept untouched. The
///   report counts the replaced keyframes per property.
/// - Samples are decimated (Ramer–Douglas–Peucker) so the written
///   piecewise-linear path stays within the configured tolerances
///   of the analysed samples, capped at
///   `max_keyframes_per_property` keyframes per property (the
///   tolerance is relaxed if the cap requires it; the report's
///   `max_*_error_*` fields carry the measured worst deviation).
///   Position X/Y are decimated jointly, so both lists share
///   keyframe times.
/// - Written keyframes use [`Interp::Linear`].
///
/// A track with no samples inside the clip changes nothing and
/// reports zeroes with `replaced_range == None`.
pub fn apply_motion_track_with_options(
    clip: &mut Clip,
    track: &MotionTrack,
    options: &TrackingApplyOptions,
) -> TrackingApplyReport {
    let mut report = TrackingApplyReport::default();

    // In-range samples in clip-relative time, sorted, de-duplicated
    // (last sample wins at a duplicated time), non-finite dropped.
    let mut samples: Vec<TrackingSample> = Vec::new();
    for s in &track.samples {
        if !s.t.is_finite() || !s.x.is_finite() || !s.y.is_finite() {
            report.samples_out_of_range += 1;
            continue;
        }
        let rel = s.t - clip.timeline_start;
        if rel < -EPS || rel > clip.duration + EPS {
            report.samples_out_of_range += 1;
            continue;
        }
        let mut sample = *s;
        sample.t = rel.clamp(0.0, clip.duration.max(0.0));
        samples.push(sample);
    }
    samples.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap_or(std::cmp::Ordering::Equal));
    samples.dedup_by(|later, earlier| {
        if (later.t - earlier.t).abs() <= EPS {
            *earlier = *later;
            true
        } else {
            false
        }
    });
    report.samples_in_range = samples.len();
    if samples.is_empty() {
        return report;
    }
    let range = (samples.first().unwrap().t, samples.last().unwrap().t);
    report.replaced_range = Some(range);

    // Position (joint X/Y decimation).
    let pos_points: Vec<(f64, [f64; 2])> = samples
        .iter()
        .map(|s| (s.t, [s.x + options.offset[0], s.y + options.offset[1]]))
        .collect();
    let pos_kept = decimate_capped(
        &pos_points,
        options.position_tolerance_px,
        options.max_keyframes_per_property,
        &|interp, actual| (interp[0] - actual[0]).hypot(interp[1] - actual[1]),
    );
    let pos_x: Vec<Keyframe> = pos_kept
        .iter()
        .map(|&i| Keyframe {
            t: pos_points[i].0,
            v: pos_points[i].1[0],
            interp: Interp::Linear,
        })
        .collect();
    let pos_y: Vec<Keyframe> = pos_kept
        .iter()
        .map(|&i| Keyframe {
            t: pos_points[i].0,
            v: pos_points[i].1[1],
            interp: Interp::Linear,
        })
        .collect();
    report.max_position_error_px = samples
        .iter()
        .map(|s| {
            let ex = eval_keyframes(&pos_x, s.t, 0.0) - (s.x + options.offset[0]);
            let ey = eval_keyframes(&pos_y, s.t, 0.0) - (s.y + options.offset[1]);
            ex.hypot(ey)
        })
        .fold(0.0, f64::max);
    report.pos_keyframes = pos_kept.len();
    report.replaced_pos = replace_keyframes_in_range(clip, KeyframeProp::PosX, range, pos_x)
        + replace_keyframes_in_range(clip, KeyframeProp::PosY, range, pos_y);

    if options.apply_scale {
        // Decimate in relative units so the tolerance means the
        // same thing whatever the clip's static scale is.
        let base = clip.transform.scale;
        let points: Vec<(f64, [f64; 1])> = samples
            .iter()
            .map(|s| {
                let rel = if s.scale.is_finite() && s.scale > 0.0 {
                    s.scale
                } else {
                    1.0
                };
                (s.t, [rel])
            })
            .collect();
        let kept = decimate_capped(
            &points,
            options.scale_tolerance,
            options.max_keyframes_per_property,
            &|interp, actual| (interp[0] - actual[0]).abs(),
        );
        let rel_kfs: Vec<Keyframe> = kept
            .iter()
            .map(|&i| Keyframe {
                t: points[i].0,
                v: points[i].1[0],
                interp: Interp::Linear,
            })
            .collect();
        report.max_scale_error = points
            .iter()
            .map(|(t, v)| (eval_keyframes(&rel_kfs, *t, 1.0) - v[0]).abs())
            .fold(0.0, f64::max);
        let kfs: Vec<Keyframe> = rel_kfs
            .iter()
            .map(|k| Keyframe {
                v: base * k.v,
                ..*k
            })
            .collect();
        report.scale_keyframes = kfs.len();
        report.replaced_scale =
            replace_keyframes_in_range(clip, KeyframeProp::Scale, range, kfs);
    }

    if options.apply_rotation {
        let base = clip.transform.rotation_deg;
        let points: Vec<(f64, [f64; 1])> = samples
            .iter()
            .map(|s| {
                let rel = if s.rotation_deg.is_finite() {
                    s.rotation_deg
                } else {
                    0.0
                };
                (s.t, [rel])
            })
            .collect();
        let kept = decimate_capped(
            &points,
            options.rotation_tolerance_deg,
            options.max_keyframes_per_property,
            &|interp, actual| (interp[0] - actual[0]).abs(),
        );
        let rel_kfs: Vec<Keyframe> = kept
            .iter()
            .map(|&i| Keyframe {
                t: points[i].0,
                v: points[i].1[0],
                interp: Interp::Linear,
            })
            .collect();
        report.max_rotation_error_deg = points
            .iter()
            .map(|(t, v)| (eval_keyframes(&rel_kfs, *t, 0.0) - v[0]).abs())
            .fold(0.0, f64::max);
        let kfs: Vec<Keyframe> = rel_kfs
            .iter()
            .map(|k| Keyframe {
                v: base + k.v,
                ..*k
            })
            .collect();
        report.rotation_keyframes = kfs.len();
        report.replaced_rotation =
            replace_keyframes_in_range(clip, KeyframeProp::Rotation, range, kfs);
    }

    report
}
