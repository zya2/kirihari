//! Colour LUTs (Phase 5): bundled `.cube` LUTs generated in code
//! plus user-supplied `.cube` files, applied with ffmpeg `lut3d`.
//!
//! `Effects::lut` stores either an empty string (none),
//! `builtin:<id>` for a bundled LUT, or a filesystem path.
//! [`lut_file_for`] resolves that to a real file, writing bundled
//! LUTs into the cache directory on first use.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Bundled LUTs as `(id, display label)`; the stored form is
/// `builtin:<id>`.
pub fn builtin_luts() -> Vec<(&'static str, &'static str)> {
    vec![
        ("teal_orange", "ティール&オレンジ"),
        ("mono", "モノクロ"),
        ("warm", "ウォーム"),
        ("fade", "フェード"),
    ]
}

/// Cache directory for generated bundled LUTs (kept separate from
/// the telop PNG cache).
fn lut_cache_dir() -> PathBuf {
    std::env::temp_dir().join("kirihari-lut")
}

/// Resolves an `Effects::lut` value to a `.cube` file path.
/// `None` for empty/unknown/missing files (the graph then skips
/// the LUT stage rather than failing the render).
pub fn lut_file_for(choice: &str) -> Option<PathBuf> {
    let choice = choice.trim();
    if choice.is_empty() {
        return None;
    }
    if let Some(id) = choice.strip_prefix("builtin:") {
        let cube = generate_cube(id)?;
        let dir = lut_cache_dir();
        let path = dir.join(format!("{id}.cube"));
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.len() > 0 {
                return Some(path);
            }
        }
        std::fs::create_dir_all(&dir).ok()?;
        // Atomic publish via a unique temp file + rename, same as
        // the telop cache: a concurrent process may win the race,
        // in which case its identical file is just as good.
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".tmp-{}-{n}-{id}.cube", std::process::id()));
        std::fs::write(&tmp, cube).ok()?;
        match std::fs::rename(&tmp, &path) {
            Ok(()) => Some(path),
            Err(_) => {
                let _ = std::fs::remove_file(&tmp);
                match std::fs::metadata(&path) {
                    Ok(meta) if meta.len() > 0 => Some(path),
                    _ => None,
                }
            }
        }
    } else {
        let path = PathBuf::from(choice);
        if path.is_file() {
            Some(path)
        } else {
            None
        }
    }
}

/// Cube size for generated LUTs (17³ entries; plenty for the smooth
/// colour transforms below and small enough to write instantly).
const CUBE_SIZE: usize = 17;

fn luma(r: f64, g: f64, b: f64) -> f64 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn clamp01(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

/// One bundled colour transform, RGB in 0..=1 → RGB in 0..=1.
/// These are deliberate approximations of the named looks, not
/// measured film stocks.
fn transform(id: &str, r: f64, g: f64, b: f64) -> Option<(f64, f64, f64)> {
    let l = luma(r, g, b);
    let (r, g, b) = match id {
        // Plain Rec.709 luma on all three channels.
        "mono" => (l, l, l),
        // Lift reds, pull blues down: late-afternoon warmth.
        "warm" => (
            clamp01(r * 1.08 + 0.02),
            clamp01(g * 1.02 + 0.005),
            clamp01(b * 0.88 - 0.01),
        ),
        // Lifted blacks, compressed whites, slight desaturation:
        // the faded-print look.
        "fade" => {
            let f = |v: f64| {
                let desat = v * 0.8 + l * 0.2;
                0.12 + 0.82 * desat.powf(0.95)
            };
            (f(r), f(g), f(b))
        }
        // Blockbuster split tone: shadows toward teal, highlights
        // toward orange, with a saturation push first.
        "teal_orange" => {
            let sat = 1.15;
            let (r, g, b) = (l + (r - l) * sat, l + (g - l) * sat, l + (b - l) * sat);
            let shadow = (1.0 - l) * (1.0 - l);
            let high = l * l;
            (
                clamp01(r + 0.10 * high - 0.05 * shadow),
                clamp01(g + 0.03 * high + 0.04 * shadow),
                clamp01(b - 0.08 * high + 0.10 * shadow),
            )
        }
        _ => return None,
    };
    Some((clamp01(r), clamp01(g), clamp01(b)))
}

/// Generates the `.cube` text for a bundled LUT id.
pub fn generate_cube(id: &str) -> Option<String> {
    // Validate the id before doing any work.
    transform(id, 0.0, 0.0, 0.0)?;
    let title = builtin_luts()
        .into_iter()
        .find(|(bid, _)| *bid == id)
        .map(|(_, label)| label)
        .unwrap_or(id);
    let mut out = String::with_capacity(CUBE_SIZE * CUBE_SIZE * CUBE_SIZE * 24);
    out.push_str(&format!("TITLE \"{title}\"\n"));
    out.push_str(&format!("LUT_3D_SIZE {CUBE_SIZE}\n"));
    out.push_str("DOMAIN_MIN 0.0 0.0 0.0\nDOMAIN_MAX 1.0 1.0 1.0\n");
    // .cube order: red varies fastest, then green, then blue.
    let denom = (CUBE_SIZE - 1) as f64;
    for bi in 0..CUBE_SIZE {
        for gi in 0..CUBE_SIZE {
            for ri in 0..CUBE_SIZE {
                let (r, g, b) =
                    transform(id, ri as f64 / denom, gi as f64 / denom, bi as f64 / denom)
                        .expect("id validated above");
                out.push_str(&format!("{r:.6} {g:.6} {b:.6}\n"));
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_list_and_cube_shape() {
        let ids: Vec<&str> = builtin_luts().into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, ["teal_orange", "mono", "warm", "fade"]);
        for id in ids {
            let cube = generate_cube(id).unwrap();
            assert!(cube.contains("LUT_3D_SIZE 17"), "{id}");
            let entries = cube
                .lines()
                .filter(|l| l.chars().next().is_some_and(|c| c.is_ascii_digit()))
                .count();
            assert_eq!(entries, 17 * 17 * 17, "{id}");
            // Every entry is three floats in 0..=1.
            for line in cube.lines().filter(|l| l.contains('.')) {
                if line.starts_with("DOMAIN") {
                    continue;
                }
                let vals: Vec<f64> = line
                    .split_whitespace()
                    .map(|s| s.parse().unwrap())
                    .collect();
                assert_eq!(vals.len(), 3, "{id}: {line}");
                assert!(vals.iter().all(|v| (0.0..=1.0).contains(v)), "{id}: {line}");
            }
        }
        assert!(generate_cube("nope").is_none());
    }

    #[test]
    fn transforms_have_expected_character() {
        // Mono collapses to grey.
        let (r, g, b) = transform("mono", 1.0, 0.0, 0.0).unwrap();
        assert!((r - g).abs() < 1e-9 && (g - b).abs() < 1e-9);
        // Warm pushes red up and blue down on mid grey.
        let (r, _, b) = transform("warm", 0.5, 0.5, 0.5).unwrap();
        assert!(r > 0.5 && b < 0.5);
        // Fade lifts black.
        let (r, _, _) = transform("fade", 0.0, 0.0, 0.0).unwrap();
        assert!(r > 0.1);
        // Teal & orange: shadows gain blue, highlights gain red.
        let (sr, _, sb) = transform("teal_orange", 0.1, 0.1, 0.1).unwrap();
        assert!(sb > sr, "shadow teal: r={sr} b={sb}");
        let (hr, _, hb) = transform("teal_orange", 0.9, 0.9, 0.9).unwrap();
        assert!(hr > hb, "highlight orange: r={hr} b={hb}");
    }

    #[test]
    fn lut_file_resolution() {
        assert!(lut_file_for("").is_none());
        assert!(lut_file_for("builtin:nope").is_none());
        assert!(lut_file_for("/nonexistent/definitely-missing.cube").is_none());
        let path = lut_file_for("builtin:mono").unwrap();
        assert!(path.is_file());
        assert!(path.starts_with(std::env::temp_dir()));
        // Second call hits the cache.
        assert_eq!(lut_file_for("builtin:mono").unwrap(), path);
        // A custom existing file resolves as-is.
        let custom = std::env::temp_dir().join("ves-lut-custom-test.cube");
        std::fs::write(&custom, generate_cube("warm").unwrap()).unwrap();
        assert_eq!(lut_file_for(custom.to_str().unwrap()).unwrap(), custom);
    }
}
