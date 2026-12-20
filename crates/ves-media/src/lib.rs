//! ves-media: FFmpeg integration for Kirihari（きりはり）.
//!
//! Everything runs the external `ffmpeg`/`ffprobe` binaries (found next
//! to the executable or on PATH). Keeping FFmpeg out-of-process means an
//! encoder crash can never take the editor down with it. whisper.cpp
//! (automatic subtitles) follows the same rule: downloaded on first
//! use into the app data folder and run as a child process.

pub mod export;
pub mod expr;
pub mod frame;
pub mod graph;
pub mod preview;
pub mod lut;
pub mod proxy;
pub mod queue;
pub mod text;
pub mod textrender;
pub mod tools;
pub mod tracking;
pub mod whisper;

pub use export::{
    build_export_plan, build_export_plan_with, export_mp4, list_encoders, measure_loudness,
    parse_encoders, parse_loudnorm_json, pick_encoder, ExportInput, ExportOptions, ExportPlan,
    ExportReport, LoudnessReport, ENCODER_PREFERENCE,
};
pub use frame::{
    export_frame_png, extract_frame, peaks_from_f32le, save_frame_png, waveform_peaks, Frame,
};
pub use preview::{
    build_preview_audio_plan, build_preview_video_plan, AudioShared, PreviewAudio,
    PreviewAudioPlan, PreviewEngine, PreviewInput, PreviewScale, PreviewVideoPlan,
};
pub use proxy::{
    generate_proxy, proxy_active, proxy_file_name, proxy_output_path, resolve_media_path, MediaUse,
    ProxyHeight, ProxyOptions,
};
pub use queue::{run_export_queue, run_queue, ExportJob, ExportJobOutcome, JobState, QueueEvent};
pub use lut::{builtin_luts, generate_cube, lut_file_for};
pub use text::{
    ensure_text_png, ensure_text_renders, fonts_dir, is_plugin_font_family, list_font_families,
    list_font_families_detailed, list_font_weights, open_fonts_dir, plugin_font_dirs, reload_fonts,
    render_text_rgba, resolved_font_label, text_cache_dir, text_render, FontFamilyInfo,
    FontReloadReport, TextRender, TextSequence, DEFAULT_WRAP_RATIO,
};
pub use tools::{
    find_tools, helper_command, no_window, open_folder_command, parse_probe_json, probe_media,
    FfmpegTools, MediaInfo,
};
pub use tracking::{
    analysis_size, analyze_tracking, canvas_point_to_source, fit_scale, source_point_to_canvas,
    TrackDirection, TrackRequest, DEFAULT_ANALYSIS_LONG_EDGE, LOST_SCORE_THRESHOLD,
};
pub use whisper::{
    default_app_data_dir, migrate_legacy_app_data, download_file, ensure_whisper_cli, ensure_whisper_model,
    export_timeline_wav16k, extract_whisper_zip, parse_whisper_json, parse_whisper_progress_line,
    transcribe, whisper_cli_args, whisper_cli_path, whisper_dir, whisper_model_path,
    whisper_status, DownloadProgress, TranscribeProgress, WhisperModel, WhisperStatus,
    WHISPER_BIN_URL, WHISPER_MODEL_BASE_URL, WHISPER_VERSION,
};

#[derive(Debug, Clone, PartialEq)]
pub enum MediaError {
    FfmpegNotFound,
    ProbeFailed(String),
    ExportFailed(String),
    FrameFailed(String),
    NoAudioStream(String),
    EmptyProject,
    Io(String),
    /// The operation was cancelled via its cancel flag; partial
    /// output files were removed.
    Cancelled,
    /// Telop PNG rendering failed (e.g. no usable font found).
    TextRenderFailed(String),
    /// Proxy generation failed.
    ProxyFailed(String),
    /// whisper download/extraction failed.
    DownloadFailed(String),
    /// whisper-cli execution or output parsing failed.
    WhisperFailed(String),
    /// Motion-tracking analysis failed or was refused (freeze
    /// frame, speed ramp, flat template, decode failure, …). The
    /// message is user-facing Japanese.
    TrackingFailed(String),
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MediaError::FfmpegNotFound => write!(
                f,
                "FFmpegが見つかりません。ffmpeg.exe と ffprobe.exe をこのソフトと同じフォルダに置くか、PATHの通った場所にインストールしてください"
            ),
            MediaError::ProbeFailed(msg) => write!(f, "素材情報の取得に失敗しました: {msg}"),
            MediaError::ExportFailed(msg) => write!(f, "書き出しに失敗しました:\n{msg}"),
            MediaError::FrameFailed(msg) => write!(f, "プレビュー取得に失敗しました: {msg}"),
            MediaError::NoAudioStream(path) => {
                write!(f, "{path} には音声ストリームがありません")
            }
            MediaError::EmptyProject => {
                write!(f, "タイムラインにクリップがありません")
            }
            MediaError::Io(msg) => write!(f, "入出力エラー: {msg}"),
            MediaError::Cancelled => write!(f, "キャンセルしました"),
            MediaError::TextRenderFailed(msg) => {
                write!(f, "テロップの描画に失敗しました: {msg}")
            }
            MediaError::ProxyFailed(msg) => {
                write!(f, "プロキシの生成に失敗しました:\n{msg}")
            }
            MediaError::DownloadFailed(msg) => {
                write!(f, "ダウンロードに失敗しました: {msg}")
            }
            MediaError::WhisperFailed(msg) => {
                write!(f, "自動字幕に失敗しました:\n{msg}")
            }
            MediaError::TrackingFailed(msg) => {
                write!(f, "モーショントラッキングに失敗しました: {msg}")
            }
        }
    }
}

impl std::error::Error for MediaError {}
