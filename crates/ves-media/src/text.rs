//! Telop (text clip) rendering plan + PNG cache (Phase 5).
//!
//! Each text clip is pre-rendered to a transparent PNG — or, for
//! per-character animation, a PNG sequence — by the in-process
//! renderer in [`crate::textrender`], then composited like an image
//! clip by the existing graph. This replaced the ffmpeg `drawtext`
//! pipeline, whose failure modes (stray `%` silently blanking the
//! line, no measured wrapping, single black outline only) are gone
//! by construction: text is never parsed by a filter language, and
//! a render that would produce a silently transparent PNG for
//! non-empty text is an `Err` the UI can show.
//!
//! The PNG is a tight block around the laid-out text with symmetric
//! margins (outline / shadow / background / animation travel), so
//! the block centre is the text centre and the graph can anchor by
//! centre (`overlay=(W-w)/2+tx:(H-h)/2+ty`, see [`crate::graph`])
//! no matter how the block size changes with style.
//!
//! [`text_render`] is pure plan-building: it resolves the font
//! (system font DB is lazily initialised once) and measures layout,
//! but writes no files. [`ensure_text_png`] performs the actual
//! render at export/preview start. Cache files live under
//! `temp_dir()/kirihari-text/`, keyed by a hash of every
//! style parameter, the resolved face identity, canvas and (for
//! sequences) fps/frame count; writes publish by rename from a
//! unique temp file/directory, so concurrent renders never see a
//! partial PNG and a lost race is not an error.

use crate::textrender::{
    display_char_count, font_generation, layout, render_final, render_layout, resolve, AnimState,
};
pub use crate::textrender::{FontFamilyInfo, FontReloadReport};
use crate::MediaError;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use ves_core::{TextAnimKind, TextProps};

/// Wrap limit: a telop line (or vertical column) may use at most
/// this fraction of the canvas width (height) before wrapping.
pub const DEFAULT_WRAP_RATIO: f64 = 0.9;

/// A rendered frame sequence for per-character animation. Frames
/// are `frame0000.png`, `frame0001.png`, … inside `dir`;
/// `pattern_path` is the ffmpeg image2 pattern (`…/frame%04d.png`).
/// Entrance animations run once and hold the last frame; Wave
/// loops one period forever.
#[derive(Debug, Clone, PartialEq)]
pub struct TextSequence {
    pub dir: PathBuf,
    pub pattern_path: PathBuf,
    pub fps: f64,
    pub frames: usize,
    pub loop_forever: bool,
    /// Sequence length in seconds (`frames / fps`).
    pub duration: f64,
}

/// One telop to render (or reuse from cache): a still PNG, or a
/// frame sequence when `sequence` is set (then `path` equals the
/// sequence pattern path).
#[derive(Debug, Clone, PartialEq)]
pub struct TextRender {
    pub props: TextProps,
    /// Project canvas size the telop was laid out for.
    pub width: u32,
    pub height: u32,
    /// Tight block dimensions (even); text centred inside.
    pub block_width: u32,
    pub block_height: u32,
    pub path: PathBuf,
    pub sequence: Option<TextSequence>,
    /// Resolved font for UI display, e.g. `Yu Gothic (700)`.
    pub font_label: String,
}

/// Cache directory for rendered telop PNGs.
pub fn text_cache_dir() -> PathBuf {
    std::env::temp_dir().join("kirihari-text")
}

/// FNV-1a 64-bit hash (deterministic across runs and platforms, no
/// extra dependency); also used for proxy cache keys.
pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    fnv1a_seeded(bytes, 0xcbf2_9ce4_8422_2325)
}

/// Two seeds give a 128-bit cache key.
fn fnv1a_seeded(bytes: &[u8], mut hash: u64) -> u64 {
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn cache_hash(key: &str) -> String {
    let bytes = key.as_bytes();
    format!(
        "{:016x}{:016x}",
        fnv1a_seeded(bytes, 0xcbf2_9ce4_8422_2325),
        fnv1a_seeded(bytes, 0x8422_2325_cbf2_9ce4)
    )
}

/// Builds the render plan for a text clip: layout dimensions,
/// sequence shape (for animated text) and cache paths. Pure — no
/// files are written; call [`ensure_text_png`] to materialise.
/// When no font is available the dimensions are estimated and
/// `ensure` returns the error.
pub fn text_render(
    props: &TextProps,
    width: u32,
    height: u32,
    clip_duration: f64,
    fps: f64,
) -> TextRender {
    let resolved = resolve(props);
    let layout = layout(props, width, height, &resolved);
    let fps = if fps.is_finite() && fps > 0.0 {
        fps
    } else {
        30.0
    };

    let sequence_shape = if props.animation.kind != TextAnimKind::None && layout.has_text {
        let (frames, loop_forever) = match props.animation.kind {
            TextAnimKind::Wave => {
                let period = props.animation.duration.max(0.1);
                (((period * fps).round() as usize).max(1), true)
            }
            _ => {
                let total = props.animation.total_duration(layout.char_count);
                let dur = if clip_duration > 0.0 {
                    clip_duration.min(total)
                } else {
                    total
                };
                (((dur * fps).ceil() as usize).max(1), false)
            }
        };
        Some((frames, loop_forever))
    } else {
        None
    };

    // The key covers every style parameter (Debug of the full
    // props), the resolved face identity (incl. the font file's
    // size/mtime stamp), canvas, block size, the sequence shape
    // and the font generation — bumped on every font reload, so
    // PNGs rendered with the previous font set are never reused.
    let key = format!(
        "v6|gen{}|{width}x{height}|{}x{}|{props:?}|{}|seq:{sequence_shape:?}@{fps:.3}",
        font_generation(),
        layout.block_w,
        layout.block_h,
        resolved.face_key
    );
    let hash = cache_hash(&key);
    let dir = text_cache_dir();
    let (path, sequence) = match sequence_shape {
        Some((frames, loop_forever)) => {
            let seq_dir = dir.join(format!("text-{hash}-seq"));
            let pattern_path = seq_dir.join("frame%04d.png");
            (
                pattern_path.clone(),
                Some(TextSequence {
                    dir: seq_dir,
                    pattern_path,
                    fps,
                    frames,
                    loop_forever,
                    duration: frames as f64 / fps,
                }),
            )
        }
        None => (dir.join(format!("text-{hash}.png")), None),
    };
    TextRender {
        props: props.clone(),
        width,
        height,
        block_width: layout.block_w,
        block_height: layout.block_h,
        path,
        sequence,
        font_label: resolved.label,
    }
}

/// Font families for the UI picker (sorted, deduplicated;
/// plugin and system families together).
pub fn list_font_families() -> Vec<String> {
    crate::textrender::list_font_families()
}

/// Font families for the UI picker with plugin families first and
/// flagged (`★` in the UI). Names are the real family names.
pub fn list_font_families_detailed() -> Vec<FontFamilyInfo> {
    crate::textrender::list_font_families_detailed()
}

/// Whether `family` comes from a plugin `fonts/` folder.
pub fn is_plugin_font_family(family: &str) -> bool {
    crate::textrender::is_plugin_font_family(family)
}

/// Plugin font folders scanned for `.ttf` / `.otf` / `.ttc`
/// (recursively), in priority order: `$VES_FONTS_DIR` when set,
/// then `fonts/` next to the executable, then `fonts/` under the
/// current directory. Missing folders scan as empty.
pub fn plugin_font_dirs() -> Vec<PathBuf> {
    crate::textrender::plugin_font_dirs()
}

/// The primary plugin folder (`$VES_FONTS_DIR` when set, else
/// `fonts/` next to the executable) — where a font pack's `fonts`
/// folder belongs.
pub fn fonts_dir() -> PathBuf {
    crate::textrender::fonts_dir()
}

/// Creates the primary plugin folder if needed and opens it in
/// the OS file manager (Explorer / Finder / xdg-open) so the user
/// can drop font files in. The child process goes through the
/// same CREATE_NO_WINDOW constructor as ffmpeg spawns; its exit
/// status is not checked (explorer.exe reports failure even when
/// it opened the folder).
pub fn open_fonts_dir() -> Result<PathBuf, MediaError> {
    let dir = fonts_dir();
    std::fs::create_dir_all(&dir).map_err(|e| {
        MediaError::Io(format!(
            "fontsフォルダを作成できませんでした（{}）: {e}",
            dir.display()
        ))
    })?;
    crate::tools::open_folder_command(&dir)
        .spawn()
        .map_err(|e| {
            MediaError::Io(format!(
                "fontsフォルダを開けませんでした（{}）: {e}",
                dir.display()
            ))
        })?;
    Ok(dir)
}

/// Rebuilds the font database (plugin folders + system fonts)
/// without restarting and invalidates the telop PNG cache, so
/// fonts added to / removed from the `fonts/` folder take effect
/// immediately. Returns what the plugin folders provided.
pub fn reload_fonts() -> FontReloadReport {
    crate::textrender::reload_font_db()
}

/// Weights available for a family (sorted, deduplicated).
pub fn list_font_weights(family: &str) -> Vec<u16> {
    crate::textrender::list_font_weights(family)
}

/// The font a style resolves to, for UI display — e.g.
/// `Yu Gothic (700)`, with a note when the requested family is
/// missing and a substitute is used, or when no font exists.
pub fn resolved_font_label(props: &TextProps) -> String {
    resolve(props).label
}

/// Renders the settled final state to straight-alpha RGBA bytes
/// (block dimensions + pixels) without touching the cache — for UI
/// preview. Animation is shown in its final state.
pub fn render_text_rgba(
    props: &TextProps,
    width: u32,
    height: u32,
) -> Result<(u32, u32, Vec<u8>), MediaError> {
    render_final(props, width, height)
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    if ext.is_empty() {
        dir.join(format!(".tmp-{}-{n}-{stem}", std::process::id()))
    } else {
        dir.join(format!(".tmp-{}-{n}-{stem}.{ext}", std::process::id()))
    }
}

fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) -> Result<(), MediaError> {
    use image::ImageEncoder;
    let file = std::fs::File::create(path).map_err(|e| MediaError::Io(e.to_string()))?;
    let encoder = image::codecs::png::PngEncoder::new_with_quality(
        std::io::BufWriter::new(file),
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::Adaptive,
    );
    encoder
        .write_image(rgba, w, h, image::ExtendedColorType::Rgba8)
        .map_err(|e| MediaError::TextRenderFailed(format!("PNGの書き込みに失敗しました: {e}")))
}

fn file_nonempty(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.len() > 0)
}

fn sequence_complete(seq: &TextSequence) -> bool {
    (0..seq.frames).all(|k| file_nonempty(&seq.dir.join(format!("frame{k:04}.png"))))
}

/// Materialises a render: renders the still PNG or every sequence
/// frame if the cache is missing, otherwise reuses it. Returns the
/// PNG path (the pattern path for sequences). Font/render failures
/// are `Err` — never a silently blank PNG for non-empty text.
pub fn ensure_text_png(render: &TextRender) -> Result<PathBuf, MediaError> {
    match &render.sequence {
        Some(seq) => {
            ensure_sequence(render, seq)?;
            Ok(seq.pattern_path.clone())
        }
        None => ensure_still(render),
    }
}

fn ensure_still(render: &TextRender) -> Result<PathBuf, MediaError> {
    if file_nonempty(&render.path) {
        return Ok(render.path.clone());
    }
    let (w, h, rgba) = render_final(&render.props, render.width, render.height)?;
    let dir = text_cache_dir();
    std::fs::create_dir_all(&dir).map_err(|e| MediaError::Io(e.to_string()))?;
    let tmp_path = unique_temp_path(&dir, "text", "png");
    if let Err(e) = write_png(&tmp_path, w, h, &rgba) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    // Atomic publish. If another process won the race (rename over
    // an open file can fail on Windows), its file is just as good.
    if let Err(e) = std::fs::rename(&tmp_path, &render.path) {
        let _ = std::fs::remove_file(&tmp_path);
        if file_nonempty(&render.path) {
            return Ok(render.path.clone());
        }
        return Err(MediaError::Io(e.to_string()));
    }
    Ok(render.path.clone())
}

fn ensure_sequence(render: &TextRender, seq: &TextSequence) -> Result<(), MediaError> {
    if sequence_complete(seq) {
        return Ok(());
    }
    let resolved = resolve(&render.props);
    let layout = layout(&render.props, render.width, render.height, &resolved);
    if layout.has_text && resolved.primary.is_none() {
        return Err(MediaError::TextRenderFailed(
            "フォントが見つかりません（システムフォントを列挙できませんでした）".into(),
        ));
    }
    let dir = text_cache_dir();
    std::fs::create_dir_all(&dir).map_err(|e| MediaError::Io(e.to_string()))?;
    let tmp_dir = unique_temp_path(&dir, "seq", "");
    std::fs::create_dir_all(&tmp_dir).map_err(|e| MediaError::Io(e.to_string()))?;

    // Entrance animations: sample frame k at k/fps, but make the
    // last frame the exact final state when the entrance completes
    // inside the sequence (it is then held for the rest of the
    // clip). When the clip truncated the entrance, the last frame
    // is simply the state at the clip end.
    let total = render
        .props
        .animation
        .total_duration(display_char_count(&render.props.text));
    let result = (0..seq.frames).try_for_each(|k| {
        let t = if seq.loop_forever {
            k as f64 / seq.fps
        } else if k + 1 == seq.frames && seq.duration >= total - 1.0 / seq.fps {
            total
        } else {
            k as f64 / seq.fps
        };
        let rgba = render_layout(&render.props, &layout, &resolved, AnimState::At(t));
        write_png(
            &tmp_dir.join(format!("frame{k:04}.png")),
            layout.block_w,
            layout.block_h,
            &rgba,
        )
    });
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(e);
    }
    // Atomic publish of the whole sequence directory.
    if std::fs::rename(&tmp_dir, &seq.dir).is_err() {
        if sequence_complete(seq) {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Ok(());
        }
        // A previous crashed run left an incomplete directory.
        let _ = std::fs::remove_dir_all(&seq.dir);
        if let Err(e) = std::fs::rename(&tmp_dir, &seq.dir) {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            if sequence_complete(seq) {
                return Ok(());
            }
            return Err(MediaError::Io(e.to_string()));
        }
    }
    Ok(())
}

/// Renders every telop in a plan (cache hits are free). The first
/// failure aborts with its error so the UI can show it.
pub fn ensure_text_renders(renders: &[TextRender]) -> Result<(), MediaError> {
    for render in renders {
        ensure_text_png(render)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ves_core::{OutlineLayer, TextAnimation};

    fn props(text: &str) -> TextProps {
        TextProps {
            font_size: 64.0,
            ..TextProps::new(text)
        }
    }

    fn count_opaque_png(path: &Path) -> usize {
        let bytes = std::fs::read(path).unwrap();
        let img = image::load_from_memory(&bytes).unwrap().to_rgba8();
        img.pixels().filter(|px| px[3] > 0).count()
    }

    #[test]
    fn plan_is_pure_and_cache_key_sensitive() {
        let a = props("こんにちは");
        let plan_a = text_render(&a, 1920, 1080, 5.0, 30.0);
        assert_eq!(plan_a, text_render(&a, 1920, 1080, 5.0, 30.0));
        assert!(plan_a.sequence.is_none());
        assert!(plan_a.path.starts_with(text_cache_dir()));
        assert!(!plan_a.font_label.is_empty());
        // Text, canvas, size, colour, outline, tracking, family all
        // feed the key.
        let variants = [
            props("こんばんは"),
            TextProps {
                font_size: 96.0,
                ..a.clone()
            },
            TextProps {
                color: [255, 0, 0, 255],
                ..a.clone()
            },
            TextProps {
                outlines: vec![OutlineLayer::default()],
                ..a.clone()
            },
            TextProps {
                tracking: 8.0,
                ..a.clone()
            },
            TextProps {
                font_family: "DejaVu Sans".into(),
                ..a.clone()
            },
            TextProps {
                vertical: true,
                ..a.clone()
            },
        ];
        for variant in &variants {
            assert_ne!(
                plan_a.path,
                text_render(variant, 1920, 1080, 5.0, 30.0).path,
                "{variant:?}"
            );
        }
        assert_ne!(plan_a.path, text_render(&a, 1280, 720, 5.0, 30.0).path);
        // Tight block: short text is far narrower than the canvas.
        assert!(plan_a.block_width < 960, "{}", plan_a.block_width);
        assert_eq!(plan_a.block_width % 2, 0);
        assert_eq!(plan_a.block_height % 2, 0);
    }

    #[test]
    fn ensure_still_renders_and_reuses_cache() {
        // Unique-ish text so the cache file starts absent even on
        // repeated test runs in the same temp dir.
        let p = props(&format!("キャッシュ確認{}", std::process::id()));
        let plan = text_render(&p, 1920, 1080, 5.0, 30.0);
        let path = ensure_text_png(&plan).unwrap();
        assert_eq!(path, plan.path);
        assert!(count_opaque_png(&path) > 100);
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        ensure_text_png(&plan).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            mtime,
            "second ensure must reuse the cache"
        );
        // Percent text renders (drawtext regression).
        let pct = text_render(&props("100%の力"), 1920, 1080, 5.0, 30.0);
        assert!(count_opaque_png(&ensure_text_png(&pct).unwrap()) > 100);
    }

    #[test]
    fn typewriter_sequence_grows_and_caches() {
        let mut p = props("タイプライター表示");
        p.animation = TextAnimation {
            kind: TextAnimKind::Typewriter,
            duration: 0.5,
            stagger: 0.1,
        };
        // 9 chars: total = 0.5 + 0.1*8 = 1.3s; clip 5s, fps 10.
        let plan = text_render(&p, 1920, 1080, 5.0, 10.0);
        let seq = plan.sequence.clone().expect("sequence planned");
        assert_eq!(seq.frames, 13);
        assert!(!seq.loop_forever);
        assert!((seq.duration - 1.3).abs() < 1e-9);
        assert_eq!(plan.path, seq.pattern_path);
        assert!(seq.pattern_path.ends_with("frame%04d.png"));

        let returned = ensure_text_png(&plan).unwrap();
        assert_eq!(returned, seq.pattern_path);
        let first = count_opaque_png(&seq.dir.join("frame0000.png"));
        let last = count_opaque_png(&seq.dir.join(format!("frame{:04}.png", seq.frames - 1)));
        assert!(first > 0 && first < last, "typewriter {first} -> {last}");
        // Cache reuse: mtime unchanged on second ensure.
        let frame0 = seq.dir.join("frame0000.png");
        let mtime = std::fs::metadata(&frame0).unwrap().modified().unwrap();
        ensure_text_png(&plan).unwrap();
        assert_eq!(
            std::fs::metadata(&frame0).unwrap().modified().unwrap(),
            mtime
        );
    }

    #[test]
    fn wave_sequence_loops_one_period() {
        let mut p = props("ウェーブ");
        p.animation = TextAnimation {
            kind: TextAnimKind::Wave,
            duration: 2.0,
            stagger: 0.05,
        };
        let plan = text_render(&p, 1920, 1080, 10.0, 30.0);
        let seq = plan.sequence.expect("sequence planned");
        assert!(seq.loop_forever);
        assert_eq!(seq.frames, 60);
        assert!((seq.duration - 2.0).abs() < 1e-9);
    }

    #[test]
    fn entrance_sequence_clipped_by_clip_duration() {
        let mut p = props("あいうえおかきくけこ");
        p.animation = TextAnimation {
            kind: TextAnimKind::CharFade,
            duration: 1.0,
            stagger: 0.2,
        };
        // Total 2.8s but the clip is 1.0s at 30fps -> 30 frames.
        let plan = text_render(&p, 1920, 1080, 1.0, 30.0);
        assert_eq!(plan.sequence.unwrap().frames, 30);
        // Empty text never sequences.
        let mut empty = props("");
        empty.animation = p.animation;
        assert!(text_render(&empty, 1920, 1080, 5.0, 30.0)
            .sequence
            .is_none());
    }

    #[test]
    fn font_listing_and_label() {
        let families = list_font_families();
        assert!(!families.is_empty());
        assert!(!list_font_weights(&families[0]).is_empty());
        let label = resolved_font_label(&props("あ"));
        assert!(label.contains('('), "{label}");
        let mut missing = props("あ");
        missing.font_family = "No Such Family XYZ".into();
        let label = resolved_font_label(&missing);
        assert!(label.contains("見つかりません"), "{label}");
    }

    #[test]
    fn render_text_rgba_matches_plan_block() {
        let p = props("プレビュー");
        let plan = text_render(&p, 1920, 1080, 5.0, 30.0);
        let (w, h, rgba) = render_text_rgba(&p, 1920, 1080).unwrap();
        assert_eq!((w, h), (plan.block_width, plan.block_height));
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        assert!(rgba.iter().skip(3).step_by(4).any(|a| *a > 0));
    }
}
