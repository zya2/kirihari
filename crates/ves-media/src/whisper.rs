//! whisper.cpp integration for automatic subtitles (UI-independent).
//!
//! Three pieces:
//!
//! * **Download management** — the whisper.cpp Windows binary zip and
//!   a ggml model are fetched into the app data folder on first use
//!   (nothing is bundled in the release zip: the small model alone
//!   is ~488 MB). Downloads stream to a `.part` file with progress
//!   and cancellation, then rename into place.
//! * **Timeline audio extraction** — the timeline mix rendered to
//!   16 kHz mono WAV, the format whisper.cpp expects.
//! * **Transcription** — `whisper-cli` run as a child process
//!   (CREATE_NO_WINDOW via [`crate::tools::helper_command`]), JSON
//!   output parsed into [`SubtitleSegment`]s ready for
//!   `Editor::add_subtitle_track` (after `split_long_segments`).
//!   Progress comes from whisper's `-pp` stderr lines
//!   (`progress = NN%`); elapsed time is reported alongside.

use crate::expr::num;
use crate::preview::{add_inputs, build_preview_audio_plan};
use crate::tools::{helper_command, FfmpegTools};
use crate::MediaError;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use ves_core::{Project, SubtitleSegment};

/// whisper.cpp release the binary download is pinned to.
pub const WHISPER_VERSION: &str = "v1.8.3";
/// Windows x64 binary zip (contains `Release/whisper-cli.exe` plus
/// the ggml/whisper DLLs it needs).
pub const WHISPER_BIN_URL: &str =
    "https://github.com/ggml-org/whisper.cpp/releases/download/v1.8.3/whisper-bin-x64.zip";
/// Model download base (Hugging Face, ggerganov/whisper.cpp).
pub const WHISPER_MODEL_BASE_URL: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main";

/// Speech-recognition model choice. `Small` is the default (good
/// Japanese accuracy); `Base` is the lighter/faster option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhisperModel {
    Base,
    Small,
}

impl WhisperModel {
    pub fn file_name(&self) -> &'static str {
        match self {
            WhisperModel::Base => "ggml-base.bin",
            WhisperModel::Small => "ggml-small.bin",
        }
    }

    pub fn url(&self) -> String {
        format!("{WHISPER_MODEL_BASE_URL}/{}", self.file_name())
    }

    /// Approximate download size in bytes (measured 2026-12-12), for
    /// UI display before the download starts.
    pub fn approx_size_bytes(&self) -> u64 {
        match self {
            WhisperModel::Base => 147_951_465,
            WhisperModel::Small => 487_601_967,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            WhisperModel::Base => "base（約148MB・高速）",
            WhisperModel::Small => "small（約488MB・高精度）",
        }
    }
}

impl Default for WhisperModel {
    fn default() -> Self {
        WhisperModel::Small
    }
}

/// App data folder name (v0.7.0 rename to Kirihari).
pub const APP_DATA_DIR_NAME: &str = "kirihari";
/// App data folder name before the rename. Only used to migrate
/// existing settings/models on first run; never written to.
pub const LEGACY_APP_DATA_DIR_NAME: &str = "video-edit-studio";

/// Parent folder that holds the app data folder:
/// `%APPDATA%` on Windows, `$XDG_DATA_HOME` (or `~/.local/share`)
/// on Linux, the temp dir as a last resort.
fn app_data_parent() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata);
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            return PathBuf::from(xdg);
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".local").join("share");
        }
    }
    std::env::temp_dir()
}

/// Migrates the pre-rename app data folder (`video-edit-studio`) to
/// the new one (`kirihari`) when the legacy folder exists and the
/// new one does not yet. Settings, my-styles, effect presets,
/// recent projects and downloaded whisper models all live in this
/// one folder, so a single rename carries everything over. Falls
/// back to a recursive copy when rename fails (e.g. across
/// filesystems); the legacy folder is left in place in that case.
/// Returns true when a migration happened. Pure path logic, kept
/// separate from [`default_app_data_dir`] for unit tests.
pub fn migrate_legacy_app_data(new_dir: &Path, legacy_dir: &Path) -> bool {
    if !legacy_dir.is_dir() || new_dir.exists() {
        return false;
    }
    if std::fs::rename(legacy_dir, new_dir).is_ok() {
        return true;
    }
    copy_dir_recursive(legacy_dir, new_dir).is_ok()
}

fn copy_dir_recursive(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_recursive(&entry.path(), &dest)?;
        } else {
            std::fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
}

/// Default per-user app data folder:
/// `%APPDATA%\kirihari` on Windows, `$XDG_DATA_HOME/kirihari`
/// (or `~/.local/share/kirihari`) on Linux. On first use, a legacy
/// `video-edit-studio` folder (pre-rename) is migrated over — see
/// [`migrate_legacy_app_data`]. Callers may pass any directory to
/// the functions below; this is just the conventional default.
pub fn default_app_data_dir() -> PathBuf {
    let parent = app_data_parent();
    let new_dir = parent.join(APP_DATA_DIR_NAME);
    static MIGRATION: std::sync::Once = std::sync::Once::new();
    MIGRATION.call_once(|| {
        migrate_legacy_app_data(&new_dir, &parent.join(LEGACY_APP_DATA_DIR_NAME));
    });
    new_dir
}

/// Directory holding the whisper binary, DLLs and models:
/// `<app_data>/whisper/`.
pub fn whisper_dir(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("whisper")
}

fn cli_file_name() -> &'static str {
    if cfg!(windows) {
        "whisper-cli.exe"
    } else {
        "whisper-cli"
    }
}

/// Expected whisper-cli path inside the whisper directory.
pub fn whisper_cli_path(app_data_dir: &Path) -> PathBuf {
    whisper_dir(app_data_dir).join(cli_file_name())
}

/// Expected model path inside the whisper directory.
pub fn whisper_model_path(app_data_dir: &Path, model: WhisperModel) -> PathBuf {
    whisper_dir(app_data_dir)
        .join("models")
        .join(model.file_name())
}

/// What is already downloaded, for UI status display.
#[derive(Debug, Clone, PartialEq)]
pub struct WhisperStatus {
    /// whisper-cli path when present.
    pub cli_path: Option<PathBuf>,
    /// `(model, path, size_bytes)` for each model present on disk.
    pub models: Vec<(WhisperModel, PathBuf, u64)>,
}

impl WhisperStatus {
    pub fn is_ready(&self, model: WhisperModel) -> bool {
        self.cli_path.is_some() && self.models.iter().any(|(m, _, _)| *m == model)
    }
}

pub fn whisper_status(app_data_dir: &Path) -> WhisperStatus {
    let cli = whisper_cli_path(app_data_dir);
    let models = [WhisperModel::Base, WhisperModel::Small]
        .into_iter()
        .filter_map(|model| {
            let path = whisper_model_path(app_data_dir, model);
            let size = std::fs::metadata(&path).ok()?.len();
            (size > 0).then_some((model, path, size))
        })
        .collect();
    WhisperStatus {
        cli_path: cli.is_file().then_some(cli),
        models,
    }
}

fn ensure_tls_provider() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // ring provider: ureq is built with rustls-no-provider so
        // the aws-lc-rs native build (NASM/CMake on Windows) is
        // avoided. Installing twice is an error we ignore — the
        // Once makes it happen at most once from here. (The
        // deprecation is only about post-quantum key exchange,
        // which download TLS does not need.)
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Download progress: bytes so far and total when the server sent a
/// Content-Length.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DownloadProgress {
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

impl DownloadProgress {
    pub fn fraction(&self) -> Option<f64> {
        self.total_bytes
            .filter(|t| *t > 0)
            .map(|t| (self.downloaded_bytes as f64 / t as f64).clamp(0.0, 1.0))
    }
}

/// Streams `url` to `dest` via a `.part` sibling file, reporting
/// progress and honouring cancellation (partial file removed,
/// [`MediaError::Cancelled`] returned). The final rename means a
/// crashed/cancelled download is never mistaken for a complete one.
pub fn download_file(
    url: &str,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(DownloadProgress),
) -> Result<(), MediaError> {
    ensure_tls_provider();
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| MediaError::Io(e.to_string()))?;
    }
    let part_path = dest.with_extension("part");
    let result = (|| -> Result<(), MediaError> {
        // OS certificate store (platform verifier) rather than the
        // bundled webpki roots, so downloads also work behind
        // TLS-inspecting proxies with a locally installed CA.
        let agent = ureq::Agent::config_builder()
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .new_agent();
        let mut response = agent
            .get(url)
            .call()
            .map_err(|e| MediaError::DownloadFailed(format!("{url}: {e}")))?;
        let total_bytes = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());
        let mut reader = response.body_mut().as_reader();
        let mut file =
            std::fs::File::create(&part_path).map_err(|e| MediaError::Io(e.to_string()))?;
        let mut downloaded: u64 = 0;
        let mut buf = [0u8; 64 * 1024];
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(MediaError::Cancelled);
            }
            let n = reader
                .read(&mut buf)
                .map_err(|e| MediaError::DownloadFailed(e.to_string()))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .map_err(|e| MediaError::Io(e.to_string()))?;
            downloaded += n as u64;
            progress(DownloadProgress {
                downloaded_bytes: downloaded,
                total_bytes,
            });
        }
        file.flush().map_err(|e| MediaError::Io(e.to_string()))?;
        drop(file);
        std::fs::rename(&part_path, dest).map_err(|e| MediaError::Io(e.to_string()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part_path);
    }
    result
}

/// Extracts the whisper binary zip into `dest_dir`, flattening the
/// `Release/` prefix the official zip uses. Path-traversal entries
/// are rejected via the zip crate's enclosed-name check.
pub fn extract_whisper_zip(zip_path: &Path, dest_dir: &Path) -> Result<PathBuf, MediaError> {
    std::fs::create_dir_all(dest_dir).map_err(|e| MediaError::Io(e.to_string()))?;
    let file = std::fs::File::open(zip_path).map_err(|e| MediaError::Io(e.to_string()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| MediaError::DownloadFailed(format!("zipを展開できません: {e}")))?;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| MediaError::DownloadFailed(e.to_string()))?;
        if entry.is_dir() {
            continue;
        }
        let Some(enclosed) = entry.enclosed_name() else {
            continue;
        };
        // Flatten: Release/whisper-cli.exe -> whisper-cli.exe, DLLs
        // alongside it (whisper-cli loads them from its own folder).
        let Some(file_name) = enclosed.file_name() else {
            continue;
        };
        let out_path = dest_dir.join(file_name);
        let mut out =
            std::fs::File::create(&out_path).map_err(|e| MediaError::Io(e.to_string()))?;
        std::io::copy(&mut entry, &mut out).map_err(|e| MediaError::Io(e.to_string()))?;
    }
    // The official zip is the Windows build; accept the .exe name
    // even when extracting on another OS (development), while
    // preferring the platform name.
    for name in [cli_file_name(), "whisper-cli.exe", "whisper-cli"] {
        let cli = dest_dir.join(name);
        if cli.is_file() {
            return Ok(cli);
        }
    }
    Err(MediaError::DownloadFailed(
        "zipの中にwhisper-cliが見つかりませんでした".into(),
    ))
}

/// Ensures whisper-cli is present under the app data folder,
/// downloading and extracting the official Windows binary zip when
/// missing. Returns the cli path. (On non-Windows this still
/// downloads the Windows zip — the release target is Windows; Linux
/// development builds whisper.cpp from source and passes the cli
/// path to [`transcribe`] directly.)
pub fn ensure_whisper_cli(
    app_data_dir: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(DownloadProgress),
) -> Result<PathBuf, MediaError> {
    let cli = whisper_cli_path(app_data_dir);
    if cli.is_file() {
        return Ok(cli);
    }
    let dir = whisper_dir(app_data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| MediaError::Io(e.to_string()))?;
    let zip_path = dir.join("whisper-bin-x64.zip");
    download_file(WHISPER_BIN_URL, &zip_path, cancel, progress)?;
    let extracted = extract_whisper_zip(&zip_path, &dir);
    let _ = std::fs::remove_file(&zip_path);
    extracted
}

/// Ensures the chosen model is present, downloading it when missing.
/// Returns the model path.
pub fn ensure_whisper_model(
    app_data_dir: &Path,
    model: WhisperModel,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(DownloadProgress),
) -> Result<PathBuf, MediaError> {
    let path = whisper_model_path(app_data_dir, model);
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 0 {
            return Ok(path);
        }
    }
    download_file(&model.url(), &path, cancel, progress)?;
    Ok(path)
}

/// Renders the whole timeline mix to a 16 kHz mono WAV for whisper.
/// Uses the preview audio graph (proxies allowed — transcription
/// does not need original quality); silence where the timeline has
/// no audio. Progress 0.0..=1.0; cancellable like export.
pub fn export_timeline_wav16k(
    tools: &FfmpegTools,
    project: &Project,
    out_path: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
) -> Result<(), MediaError> {
    let plan = build_preview_audio_plan(project, 0.0, 16000)?;
    let mut cmd = tools.ffmpeg_command();
    cmd.args(["-y", "-hide_banner", "-nostats", "-progress", "pipe:1"]);
    add_inputs(&mut cmd, &plan.inputs);
    cmd.arg("-filter_complex")
        .arg(&plan.filter_complex)
        .args(["-map", "[aout]"])
        .args(["-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
        .args(["-t", &num(plan.duration)])
        .arg(out_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| MediaError::Io(e.to_string()))?;
    let mut stderr_pipe = child.stderr.take().unwrap();
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stderr_pipe.read_to_string(&mut buf);
        buf
    });
    let mut cancelled = false;
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines() {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                let _ = child.kill();
                break;
            }
            let Ok(line) = line else { break };
            if let Some(value) = line.strip_prefix("out_time_ms=") {
                if let Ok(ms) = value.trim().parse::<f64>() {
                    if plan.duration > 0.0 {
                        progress((ms / 1_000_000.0 / plan.duration).clamp(0.0, 1.0));
                    }
                }
            }
        }
    }
    let status = child.wait().map_err(|e| MediaError::Io(e.to_string()))?;
    let stderr = stderr_thread.join().unwrap_or_default();
    if cancelled || cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(out_path);
        return Err(MediaError::Cancelled);
    }
    if !status.success() {
        let _ = std::fs::remove_file(out_path);
        return Err(MediaError::WhisperFailed(format!(
            "音声の書き出しに失敗しました: {}",
            stderr.lines().last().unwrap_or("")
        )));
    }
    progress(1.0);
    Ok(())
}

/// Transcription progress: whisper's own percent (when reported)
/// plus elapsed wall time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TranscribeProgress {
    /// 0.0..=1.0 from whisper `-pp` lines, `None` until the first
    /// progress line arrives.
    pub fraction: Option<f64>,
    pub elapsed: Duration,
}

/// Parses one whisper stderr progress line
/// (`whisper_print_progress_callback: progress =  42%`).
pub fn parse_whisper_progress_line(line: &str) -> Option<f64> {
    let (_, rest) = line.split_once("progress =")?;
    let percent: f64 = rest.trim().trim_end_matches('%').trim().parse().ok()?;
    Some((percent / 100.0).clamp(0.0, 1.0))
}

/// Parses whisper-cli `-oj` JSON output into segments. Uses the
/// millisecond `offsets`; empty/whitespace segments are dropped and
/// text is trimmed.
pub fn parse_whisper_json(text: &str) -> Result<Vec<SubtitleSegment>, MediaError> {
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| MediaError::WhisperFailed(format!("whisperのJSONを読めません: {e}")))?;
    let items = value
        .get("transcription")
        .and_then(|t| t.as_array())
        .ok_or_else(|| {
            MediaError::WhisperFailed("whisperのJSONにtranscriptionがありません".into())
        })?;
    let mut segments = Vec::new();
    for item in items {
        let offsets = item.get("offsets");
        let from_ms = offsets
            .and_then(|o| o.get("from"))
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let to_ms = offsets
            .and_then(|o| o.get("to"))
            .and_then(|v| v.as_f64())
            .unwrap_or(from_ms);
        let text = item
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if text.is_empty() {
            continue;
        }
        segments.push(SubtitleSegment {
            start: from_ms / 1000.0,
            end: (to_ms / 1000.0).max(from_ms / 1000.0),
            text,
        });
    }
    Ok(segments)
}

/// Builds the whisper-cli argument list (pure, for testing).
/// `out_base` is the `-of` prefix; whisper writes `<out_base>.json`.
pub fn whisper_cli_args(
    model_path: &Path,
    wav_path: &Path,
    language: &str,
    out_base: &Path,
) -> Vec<String> {
    vec![
        "-m".to_string(),
        model_path.to_string_lossy().into_owned(),
        "-f".to_string(),
        wav_path.to_string_lossy().into_owned(),
        "-l".to_string(),
        language.to_string(),
        "-oj".to_string(),
        "-of".to_string(),
        out_base.to_string_lossy().into_owned(),
        "-pp".to_string(),
    ]
}

/// Runs whisper-cli on a 16 kHz WAV and returns the segments.
/// `language` is a whisper language code (`"ja"`, `"en"`, …) or
/// `"auto"`. Cancellation kills the child process.
pub fn transcribe(
    cli_path: &Path,
    model_path: &Path,
    wav_path: &Path,
    language: &str,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(TranscribeProgress),
) -> Result<Vec<SubtitleSegment>, MediaError> {
    if !cli_path.is_file() {
        return Err(MediaError::WhisperFailed(format!(
            "whisper-cliが見つかりません: {}",
            cli_path.display()
        )));
    }
    if !model_path.is_file() {
        return Err(MediaError::WhisperFailed(format!(
            "モデルが見つかりません: {}",
            model_path.display()
        )));
    }
    let out_base = wav_path.with_extension("whisper");
    // whisper appends ".json" to the -of prefix verbatim.
    let json_path = {
        let mut name = out_base.as_os_str().to_owned();
        name.push(".json");
        PathBuf::from(name)
    };
    let _ = std::fs::remove_file(&json_path);

    let mut cmd = helper_command(cli_path);
    cmd.args(whisper_cli_args(model_path, wav_path, language, &out_base))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| MediaError::WhisperFailed(format!("whisper-cliを起動できません: {e}")))?;
    // Drain stdout so a chatty child cannot block on a full pipe.
    if let Some(mut stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
        });
    }
    let started = Instant::now();
    let mut stderr_tail: Vec<String> = Vec::new();
    let mut cancelled = false;
    if let Some(stderr) = child.stderr.take() {
        for line in BufReader::new(stderr).lines() {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                let _ = child.kill();
                break;
            }
            let Ok(line) = line else { break };
            if let Some(fraction) = parse_whisper_progress_line(&line) {
                progress(TranscribeProgress {
                    fraction: Some(fraction),
                    elapsed: started.elapsed(),
                });
            }
            stderr_tail.push(line);
            if stderr_tail.len() > 12 {
                stderr_tail.remove(0);
            }
        }
    }
    let status = child.wait().map_err(|e| MediaError::Io(e.to_string()))?;
    if cancelled || cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&json_path);
        return Err(MediaError::Cancelled);
    }
    if !status.success() {
        return Err(MediaError::WhisperFailed(format!(
            "whisper-cliが失敗しました:\n{}",
            stderr_tail.join("\n")
        )));
    }
    let json_text = std::fs::read_to_string(&json_path)
        .map_err(|e| MediaError::WhisperFailed(format!("whisperのJSON出力がありません: {e}")))?;
    let segments = parse_whisper_json(&json_text)?;
    progress(TranscribeProgress {
        fraction: Some(1.0),
        elapsed: started.elapsed(),
    });
    Ok(segments)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_line_parsing() {
        assert_eq!(
            parse_whisper_progress_line("whisper_print_progress_callback: progress =  42%"),
            Some(0.42)
        );
        assert_eq!(parse_whisper_progress_line("whisper_init: loading"), None);
    }

    #[test]
    fn cli_args_shape() {
        let args = whisper_cli_args(
            Path::new("models/ggml-small.bin"),
            Path::new("audio.wav"),
            "ja",
            Path::new("audio.whisper"),
        );
        assert_eq!(
            args,
            vec![
                "-m",
                "models/ggml-small.bin",
                "-f",
                "audio.wav",
                "-l",
                "ja",
                "-oj",
                "-of",
                "audio.whisper",
                "-pp"
            ]
        );
    }

    #[test]
    fn parse_json_fixture() {
        let json = r#"{
          "systeminfo": "test",
          "model": {"type": "small"},
          "transcription": [
            {"timestamps": {"from": "00:00:00,000", "to": "00:00:02,340"},
             "offsets": {"from": 0, "to": 2340},
             "text": " こんにちは、世界。"},
            {"timestamps": {"from": "00:00:02,340", "to": "00:00:04,000"},
             "offsets": {"from": 2340, "to": 4000},
             "text": "   "},
            {"timestamps": {"from": "00:00:04,000", "to": "00:00:06,500"},
             "offsets": {"from": 4000, "to": 6500},
             "text": " テストです。"}
          ]
        }"#;
        let segments = parse_whisper_json(json).unwrap();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].text, "こんにちは、世界。");
        assert!((segments[0].end - 2.34).abs() < 1e-9);
        assert!((segments[1].start - 4.0).abs() < 1e-9);
        assert!(parse_whisper_json("{}").is_err());
        assert!(parse_whisper_json("not json").is_err());
    }

    #[test]
    fn model_urls_and_paths() {
        assert_eq!(
            WhisperModel::Small.url(),
            "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-small.bin"
        );
        let dir = Path::new("/data");
        assert!(
            whisper_model_path(dir, WhisperModel::Base).ends_with("whisper/models/ggml-base.bin")
        );
        let status = whisper_status(Path::new("/nonexistent-ves-test"));
        assert!(status.cli_path.is_none());
        assert!(!status.is_ready(WhisperModel::Small));
    }

    #[test]
    fn legacy_app_data_migration() {
        let base = std::env::temp_dir().join(format!(
            "kirihari-migrate-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let legacy = base.join(LEGACY_APP_DATA_DIR_NAME);
        let new_dir = base.join(APP_DATA_DIR_NAME);
        // Nothing to migrate yet.
        assert!(!migrate_legacy_app_data(&new_dir, &legacy));
        assert!(!new_dir.exists());
        // Legacy folder with settings + a downloaded model.
        std::fs::create_dir_all(legacy.join("whisper/models")).unwrap();
        std::fs::write(legacy.join("settings.json"), "{}").unwrap();
        std::fs::write(legacy.join("whisper/models/ggml-small.bin"), b"x").unwrap();
        assert!(migrate_legacy_app_data(&new_dir, &legacy));
        assert!(new_dir.join("settings.json").is_file());
        assert!(new_dir.join("whisper/models/ggml-small.bin").is_file());
        assert!(!legacy.exists(), "rename moves the folder");
        // Second run: new folder exists, legacy recreated -> untouched.
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("settings.json"), "old").unwrap();
        assert!(!migrate_legacy_app_data(&new_dir, &legacy));
        assert_eq!(
            std::fs::read_to_string(new_dir.join("settings.json")).unwrap(),
            "{}"
        );
        std::fs::remove_dir_all(&base).ok();
    }
}
