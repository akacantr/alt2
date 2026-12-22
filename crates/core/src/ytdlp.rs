use crate::control::DownloadCommand;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;
use url::Url;

#[cfg(windows)]
struct ChildProcessJob(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
// A Windows kernel handle may be closed from any thread; ownership is unique.
unsafe impl Send for ChildProcessJob {}

#[cfg(not(windows))]
struct ChildProcessJob;

#[cfg(windows)]
impl ChildProcessJob {
    fn assign(child: &tokio::process::Child) -> std::io::Result<Self> {
        use std::mem::{size_of, zeroed};
        use std::ptr::null;
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        // SAFETY: CreateJobObjectW is called with null optional attributes/name.
        let handle = unsafe { CreateJobObjectW(null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: The structure is a plain Win32 POD; all-zero is the documented
        // baseline before setting the single limit flag used by this job.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` is correctly sized and remains alive for the call.
        let configured = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            let error = std::io::Error::last_os_error();
            // SAFETY: handle was created above and has not been closed.
            unsafe { CloseHandle(handle) };
            return Err(error);
        }
        let process: HANDLE = child.raw_handle().ok_or_else(|| {
            // SAFETY: handle was created above and has not been closed.
            unsafe { CloseHandle(handle) };
            std::io::Error::other("yt-dlp child process handle is unavailable")
        })?;
        // SAFETY: The child handle is borrowed from the live Tokio Child.
        let assigned = unsafe { AssignProcessToJobObject(handle, process) };
        if assigned == 0 {
            let error = std::io::Error::last_os_error();
            // SAFETY: handle was created above and has not been closed.
            unsafe { CloseHandle(handle) };
            return Err(error);
        }
        Ok(Self(handle))
    }
}

#[cfg(not(windows))]
impl ChildProcessJob {
    fn assign(_child: &tokio::process::Child) -> std::io::Result<Self> {
        Ok(Self)
    }
}

#[cfg(windows)]
impl Drop for ChildProcessJob {
    fn drop(&mut self) {
        // Closing the last job handle terminates yt-dlp and every descendant.
        // SAFETY: this RAII value uniquely owns the valid job handle.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

static NEXT_YTDLP_JOB_ID: AtomicU64 = AtomicU64::new(1);
static RESERVED_OUTPUT_PATHS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[derive(Debug, thiserror::Error)]
pub enum YtDlpError {
    #[error("Geçersiz veya desteklenmeyen bağlantı; yalnızca kimlik bilgisi içermeyen HTTP/HTTPS adresleri kullanılabilir")]
    InvalidUrl,
    #[error("yt-dlp çalıştırılamadı (kurulu ve PATH'te mi?): {0}")]
    Io(#[from] std::io::Error),
    #[error("yt-dlp hata verdi: {0}")]
    Failed(String),
    #[error("yt-dlp çıktısı çözümlenemedi: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("yt-dlp kaynak analizi zaman aşımına uğradı")]
    Timeout,
    #[error("yt-dlp tamamlandı ancak çıktı dosyasının yolu alınamadı: {0}")]
    MissingOutputPath(String),
    #[error("Download paused")]
    Paused,
    #[error("Download cancelled")]
    Cancelled,
}

impl YtDlpError {
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Io(error) => {
                error.kind() == std::io::ErrorKind::TimedOut
                    || error.kind() == std::io::ErrorKind::ConnectionReset
                    || error.kind() == std::io::ErrorKind::ConnectionAborted
            }
            Self::Failed(message) => {
                let message = message.to_ascii_lowercase();
                [408, 429, 500, 501, 502, 503, 504, 507, 508, 509]
                    .iter()
                    .any(|code| {
                        message.contains(&format!("http error {code}"))
                            || message.contains(&format!("http {code}"))
                            || message.contains(&format!("status code {code}"))
                    })
                    || [
                        "timed out",
                        "timeout",
                        "connection reset",
                        "connection aborted",
                        "connection refused",
                        "remote end closed connection",
                        "temporary failure",
                        "network is unreachable",
                    ]
                    .iter()
                    .any(|needle| message.contains(needle))
            }
            Self::Timeout => true,
            Self::Paused
            | Self::Cancelled
            | Self::Parse(_)
            | Self::MissingOutputPath(_)
            | Self::InvalidUrl => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Format {
    pub format_id: Option<String>,
    pub ext: Option<String>,
    pub height: Option<u32>,
    pub width: Option<u32>,
    pub fps: Option<f64>,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
    pub tbr: Option<f64>,
    pub abr: Option<f64>,
    pub filesize: Option<u64>,
    pub filesize_approx: Option<u64>,
    pub format_note: Option<String>,
    pub dynamic_range: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaInfo {
    pub id: Option<String>,
    pub title: Option<String>,
    pub uploader: Option<String>,
    pub duration: Option<f64>,
    #[serde(default)]
    pub ext: Option<String>,
    #[serde(default)]
    pub webpage_url: Option<String>,
    #[serde(default)]
    pub original_url: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub extractor: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub thumbnail: Option<String>,
    #[serde(rename = "_type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub formats: Vec<Format>,
    #[serde(default)]
    pub entries: Vec<serde_json::Value>,
    #[serde(default)]
    #[serde(alias = "n_entries")]
    pub playlist_count: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistEntry {
    pub index: usize,
    pub title: String,
    #[serde(default)]
    pub id: Option<String>,
    pub url: String,
}

impl MediaInfo {
    pub fn is_playlist(&self) -> bool {
        self.kind.as_deref() == Some("playlist")
    }

    pub fn playlist_entry_count(&self) -> usize {
        // yt-dlp progress markers use the original 1-based playlist position.
        // Keep null/unavailable slots in the denominator so those positions
        // remain aligned with the aggregate progress shown by the app.
        self.playlist_count
            .filter(|count| *count > 0)
            .unwrap_or(self.entries.len())
    }

    /// Detects whether this media item is an animated GIF (including MP4-backed
    /// GIFs from Twitter/X, Tenor, Giphy, and Imgur) while avoiding false positives
    /// on regular videos that have audio tracks.
    pub fn is_gif(&self) -> bool {
        // 1. Twitter/X GIF CDN path (`/tweet_video/`) is exclusively used for GIFs
        let has_tweet_video = self
            .url
            .as_deref()
            .is_some_and(|u| u.contains("/tweet_video/"))
            || self.formats.iter().any(|f| {
                f.url
                    .as_deref()
                    .is_some_and(|u| u.contains("/tweet_video/"))
            });
        if has_tweet_video {
            return true;
        }

        // 2. Explicit gif extension or .gif / .gifv URL suffix
        if self
            .ext
            .as_deref()
            .is_some_and(|e| e.eq_ignore_ascii_case("gif"))
        {
            return true;
        }
        let url_ends_with_gif = [
            self.webpage_url.as_deref(),
            self.original_url.as_deref(),
            self.url.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|u| {
            let clean = u
                .split(['?', '#'])
                .next()
                .unwrap_or(u)
                .to_ascii_lowercase();
            clean.ends_with(".gif") || clean.ends_with(".gifv")
        });
        if url_ends_with_gif {
            return true;
        }

        // 3. Dedicated GIF platforms (Tenor / Giphy)
        let extractor_lower = self
            .extractor
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        if extractor_lower.contains("tenor") || extractor_lower.contains("giphy") {
            return true;
        }

        // 4. Imgur or Twitter silent short clip (< 30s) with no audio across all formats
        if (extractor_lower.contains("imgur") || extractor_lower.contains("twitter"))
            && !self.formats.is_empty()
        {
            let all_silent = self.formats.iter().all(|f| {
                f.acodec
                    .as_deref()
                    .is_none_or(|a| a.eq_ignore_ascii_case("none") || a.trim().is_empty())
            });
            let short_duration = self.duration.is_some_and(|d| d > 0.0 && d < 30.0);
            if all_silent && short_duration {
                return true;
            }
        }

        false
    }

    /// Returns the highest reported video FPS across formats, if available.
    pub fn source_fps(&self) -> Option<f64> {
        let max_fps = self
            .formats
            .iter()
            .filter(|f| has_video(f))
            .filter_map(|f| f.fps)
            .filter(|fps| fps.is_finite() && *fps > 0.0)
            .fold(0.0_f64, f64::max);
        (max_fps > 0.0).then_some(max_fps)
    }
}

#[derive(Debug, Clone)]
pub struct QualityOption {
    pub label: String,
    pub args: Vec<String>,
}

impl QualityOption {
    fn new(label: impl Into<String>, args: &[&str]) -> Self {
        Self {
            label: label.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
        }
    }
}

pub fn quality_options(info: &MediaInfo) -> Vec<QualityOption> {
    let mut opts = vec![QualityOption::new(
        "En iyi kalite (otomatik)",
        &[
            "-f",
            "bv+ba/b",
            "--merge-output-format",
            "mp4",
            "--remux-video",
            "mp4",
        ],
    )];

    let mut heights: Vec<u32> = info
        .formats
        .iter()
        .filter(|f| has_video(f))
        .filter_map(|f| f.height)
        .collect();
    heights.sort_unstable_by(|a, b| b.cmp(a));
    heights.dedup();

    for h in heights {
        let selector = format!("bv[height<={h}]+ba/b[height<={h}]");
        let fps = info
            .formats
            .iter()
            .filter(|format| has_video(format) && format.height == Some(h))
            .filter_map(|format| format.fps)
            .fold(0.0_f64, f64::max);
        let resolution_label = if fps > 30.0 {
            format!("{h}p{}", fps.round() as u32)
        } else {
            format!("{h}p")
        };
        opts.push(QualityOption {
            label: format!("{resolution_label} (mp4)"),
            args: vec![
                "-f".into(),
                selector,
                "--merge-output-format".into(),
                "mp4".into(),
                "--remux-video".into(),
                "mp4".into(),
            ],
        });
    }

    opts.push(QualityOption::new(
        "Sadece ses (MP3)",
        &["-x", "--audio-format", "mp3", "--audio-quality", "0"],
    ));
    opts
}

fn has_video(format: &Format) -> bool {
    format
        .vcodec
        .as_deref()
        .is_some_and(|codec| !codec.eq_ignore_ascii_case("none"))
}

fn normalize_media_url(input: &str) -> Result<String, YtDlpError> {
    let input = input.trim();
    if input.len() > 8192 || input.chars().any(char::is_whitespace) {
        return Err(YtDlpError::InvalidUrl);
    }
    let candidate = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    };
    let parsed = Url::parse(&candidate).map_err(|_| YtDlpError::InvalidUrl)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(YtDlpError::InvalidUrl);
    }
    Ok(parsed.to_string())
}

#[derive(Debug, Clone)]
pub struct Progress {
    pub percent: f32,
    pub speed: String,
    pub eta: String,
    pub playlist_index: Option<usize>,
    pub playlist_count: Option<usize>,
    pub format_id: Option<String>,
    pub video_completed: bool,
    pub postprocessing: bool,
    pub postprocess_time_secs: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
pub struct DownloadJob {
    pub id: u64,
    pub is_playlist: bool,
}

impl Progress {
    fn parse(line: &str) -> Option<Self> {
        let rest = line.strip_prefix("ALT2|")?;
        let mut it = rest.split('|');
        let percent = it
            .next()?
            .trim()
            .trim_end_matches('%')
            .trim()
            .parse::<f32>()
            .ok()?;
        if !percent.is_finite() {
            return None;
        }
        let speed = it.next()?.trim().to_string();
        let eta = it.next()?.trim().to_string();
        let playlist_index = it.next().and_then(parse_positive_usize);
        let playlist_count = it.next().and_then(parse_positive_usize);
        let format_id = it
            .next()
            .map(str::trim)
            .filter(|value| !value.is_empty() && *value != "NA")
            .map(str::to_string);
        Some(Self {
            percent,
            speed,
            eta,
            playlist_index,
            playlist_count,
            format_id,
            video_completed: false,
            postprocessing: false,
            postprocess_time_secs: None,
        })
    }

    pub fn overall_percent(&self) -> Option<f32> {
        self.overall_percent_for(self.playlist_count?)
    }

    pub fn overall_percent_for(&self, known_count: usize) -> Option<f32> {
        let index = self.playlist_index?;
        let count = self.playlist_count.unwrap_or(known_count);
        if count == 0 {
            return None;
        }
        if index > count {
            return None;
        }
        Some(
            ((((index - 1) as f32 + self.percent.clamp(0.0, 100.0) / 100.0) / count as f32)
                * 100.0)
                .clamp(0.0, 100.0),
        )
    }
}

fn parse_positive_usize(value: &str) -> Option<usize> {
    value
        .trim()
        .parse::<usize>()
        .ok()
        .filter(|value| *value > 0)
}

fn playlist_entry_url(entry: &serde_json::Value) -> Option<String> {
    for key in ["webpage_url", "original_url", "url"] {
        if let Some(value) = entry.get(key).and_then(serde_json::Value::as_str) {
            if value.starts_with("https://") || value.starts_with("http://") {
                return Some(value.to_string());
            }
        }
    }
    let extractor = entry
        .get("ie_key")
        .or_else(|| entry.get("extractor_key"))
        .and_then(serde_json::Value::as_str)?;
    if extractor.eq_ignore_ascii_case("youtube") {
        let id = entry.get("id").and_then(serde_json::Value::as_str)?;
        if !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Some(format!("https://www.youtube.com/watch?v={id}"));
        }
    }
    None
}

fn parse_playlist_entries(entries: &[serde_json::Value]) -> Vec<PlaylistEntry> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let url = playlist_entry_url(entry)?;
            Some(PlaylistEntry {
                index: index + 1,
                title: entry
                    .get("title")
                    .and_then(serde_json::Value::as_str)
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or("Untitled video")
                    .to_string(),
                id: entry
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .filter(|id| {
                        !id.is_empty()
                            && id.len() <= 128
                            && id.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
                            })
                    })
                    .map(str::to_string),
                url,
            })
        })
        .collect()
}

fn parse_output_path(line: &str) -> Option<PathBuf> {
    let raw = line.strip_prefix("ALT2FILE|")?.trim();
    clean_candidate_path(raw)
}

fn clean_candidate_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw
        .trim()
        .trim_matches(|c| c == '\r' || c == '\n')
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("NA")
        || trimmed.eq_ignore_ascii_case("None")
    {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

/// Extracts a candidate output file path from standard `yt-dlp` stdout lines
/// as a fallback when `--print-to-file` did not yield an existing path.
fn extract_stdout_path_candidate(line: &str) -> Option<PathBuf> {
    let trimmed = line.trim();
    if let Some(p) = parse_output_path(trimmed) {
        return Some(p);
    }
    if let Some(rest) = trimmed.strip_prefix("[Merger] Merging formats into ") {
        return clean_candidate_path(rest);
    }
    if let Some(rest) = trimmed.strip_prefix("[ExtractAudio] Destination: ") {
        return clean_candidate_path(rest);
    }
    if let Some(rest) = trimmed.strip_prefix("[download] Destination: ") {
        return clean_candidate_path(rest);
    }
    if let Some(rest) = trimmed.strip_prefix("[download] ") {
        if let Some(path_part) = rest.strip_suffix(" has already been downloaded") {
            return clean_candidate_path(path_part);
        }
    }
    if trimmed.starts_with("[VideoRemuxer]") {
        if let Some((_, dest)) = trimmed.rsplit_once("Destination: ") {
            return clean_candidate_path(dest);
        }
        if let Some((_, dest)) = trimmed.rsplit_once(" to ") {
            return clean_candidate_path(dest);
        }
    }
    if trimmed.starts_with("[MoveFiles]") {
        if let Some((_, dest)) = trimmed.rsplit_once(" to ") {
            return clean_candidate_path(dest);
        }
    }
    None
}

fn resolve_candidate_on_disk(
    candidate: &Path,
    work_dir: &Path,
    out_dir: &Path,
) -> Option<PathBuf> {
    if candidate.is_absolute() {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    let in_work = work_dir.join(candidate);
    if in_work.is_file() {
        return Some(in_work);
    }
    let in_out = out_dir.join(candidate);
    if in_out.is_file() {
        return Some(in_out);
    }
    None
}

/// Resolves the final downloaded media file path using a priority-ordered strategy:
/// 1. `--print-to-file` UTF-8 output file (scanned from bottom to top, filtering `NA`/`None`/blank).
/// 2. Fallback scan of `stdout` lines (`[Merger]`, `[VideoRemuxer]`, `[ExtractAudio]`, `[MoveFiles]`,
///    `[download] Destination:`, `[download] ... has already been downloaded`).
fn resolve_output_path(
    temp_file: &Path,
    stdout_lines: &[String],
    work_dir: &Path,
    out_dir: &Path,
) -> Option<PathBuf> {
    // Priority 1: --print-to-file output file (UTF-8, bottom-to-top)
    if let Ok(bytes) = std::fs::read(temp_file) {
        let content = String::from_utf8_lossy(&bytes);
        for line in content.lines().rev() {
            if let Some(candidate) = clean_candidate_path(line) {
                if let Some(found) = resolve_candidate_on_disk(&candidate, work_dir, out_dir) {
                    return Some(found);
                }
            }
        }
    }

    // Priority 2: stdout fallback parser (bottom-to-top)
    for line in stdout_lines.iter().rev() {
        if let Some(candidate) = extract_stdout_path_candidate(line) {
            if let Some(found) = resolve_candidate_on_disk(&candidate, work_dir, out_dir) {
                return Some(found);
            }
        }
    }

    None
}

/// RAII guard that creates a unique temporary path for `--print-to-file` and
/// automatically deletes it on drop (success, error, or cancellation).
struct TempPathGuard {
    path: PathBuf,
}

impl TempPathGuard {
    fn new_in_temp_dir() -> Self {
        static NEXT_TEMP_FILE_ID: AtomicU64 = AtomicU64::new(1);
        let seq = NEXT_TEMP_FILE_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "alt2_out_{}_{}.txt",
            std::process::id(),
            seq
        ));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn parse_video_completed(line: &str) -> Option<(Option<usize>, Option<usize>)> {
    let rest = line.strip_prefix("ALT2DONE|")?;
    let mut fields = rest.split('|');
    Some((
        fields.next().and_then(parse_positive_usize),
        fields.next().and_then(parse_positive_usize),
    ))
}

fn parse_postprocess_status(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("ALT2PP|")?;
    let status = rest.split('|').next()?.trim();
    if status.is_empty() || status == "NA" {
        None
    } else {
        Some(status)
    }
}

fn parse_ffmpeg_time_secs(line: &str) -> Option<f64> {
    let trimmed = line.trim();
    if let Some(us) = trimmed.strip_prefix("out_time_us=") {
        let val = us.trim().parse::<i64>().ok()?;
        if val >= 0 {
            return Some(val as f64 / 1_000_000.0);
        }
    }
    if let Some(ms) = trimmed.strip_prefix("out_time_ms=") {
        // ffmpeg's -progress reports out_time_ms in microseconds despite the name
        let val = ms.trim().parse::<i64>().ok()?;
        if val >= 0 {
            return Some(val as f64 / 1_000_000.0);
        }
    }
    if let Some(idx) = trimmed.find("time=") {
        let after = &trimmed[idx + 5..];
        let token = after.split_whitespace().next()?;
        return parse_hms_time(token);
    }
    None
}

fn parse_hms_time(token: &str) -> Option<f64> {
    let mut parts = token.split(':');
    let h = parts.next()?.parse::<f64>().ok()?;
    let m = parts.next()?.parse::<f64>().ok()?;
    let s = parts.next()?.parse::<f64>().ok()?;
    if h.is_finite() && m.is_finite() && s.is_finite() && h >= 0.0 && m >= 0.0 && s >= 0.0 {
        Some(h * 3600.0 + m * 60.0 + s)
    } else {
        None
    }
}

fn contains_download_error(stderr: &str) -> bool {
    stderr
        .lines()
        .any(|line| line.trim_start().starts_with("ERROR:"))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadOptions {
    pub is_audio_only: bool,
    pub audio_format: String,
    pub video_container: String,
    pub embed_metadata: bool,
    pub embed_subtitles: bool,
    pub cookies_from_browser: Option<String>,
    pub speed_limit: Option<String>,
    pub extra_args: Vec<String>,
}

impl DownloadOptions {
    /// Converts structured download preferences into `yt-dlp` CLI arguments.
    /// Automatically omits `--embed-thumbnail` for audio-only `wav` downloads
    /// because the WAV container does not support embedded cover art.
    pub fn to_ytdlp_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.embed_metadata {
            args.push("--embed-metadata".into());
            let is_wav_audio =
                self.is_audio_only && self.audio_format.trim().eq_ignore_ascii_case("wav");
            if !is_wav_audio {
                args.push("--embed-thumbnail".into());
            }
        }
        if self.embed_subtitles {
            args.push("--embed-subs".into());
        }
        if let Some(browser) = self
            .cookies_from_browser
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
        {
            args.push("--cookies-from-browser".into());
            args.push(browser.to_ascii_lowercase());
        }
        if let Some(limit) = self
            .speed_limit
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            args.push("--limit-rate".into());
            args.push(limit.to_string());
        }
        args.extend(self.extra_args.iter().cloned());
        args
    }
}

/// Safely splits whitespace-separated extra CLI arguments while respecting
/// single and double quotes.
pub fn parse_extra_args_str(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;

    for ch in input.chars() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
            }
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
            }
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

#[derive(Debug, Clone)]
pub struct YtDlp {
    pub bin: PathBuf,
    pub ffmpeg: Option<PathBuf>,
    /// Optional explicit JavaScript runtime for extractors that need it.
    pub js_runtime: Option<PathBuf>,
    pub output_template: Option<String>,
    pub extra_args: Vec<String>,
}

impl Default for YtDlp {
    fn default() -> Self {
        Self {
            bin: PathBuf::from("yt-dlp"),
            ffmpeg: None,
            js_runtime: None,
            output_template: None,
            extra_args: Vec::new(),
        }
    }
}

impl YtDlp {
    pub fn new(bin: impl Into<PathBuf>) -> Self {
        Self {
            bin: bin.into(),
            ffmpeg: None,
            js_runtime: None,
            output_template: None,
            extra_args: Vec::new(),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.stdin(Stdio::null())
            .kill_on_drop(true)
            .env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8");
        if let Some(ff) = &self.ffmpeg {
            cmd.arg("--ffmpeg-location").arg(ff);
        }
        if let Some(runtime) = &self.js_runtime {
            cmd.arg("--js-runtimes")
                .arg(format!("deno:{}", runtime.display()));
        }
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        cmd
    }

    fn build_download_command(
        &self,
        url: &str,
        work_dir: &Path,
        temp_output_file: &Path,
        option: &QualityOption,
        is_playlist: bool,
    ) -> Command {
        let playlist_flag = playlist_flag(is_playlist);
        let output_template = self
            .output_template
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("%(title)s [%(id)s].%(ext)s");
        let mut command = self.command();
        command
            .args([
                "--no-simulate",
                "--progress",
                "--newline",
                "--continue",
                "--retries", "1",
                "--fragment-retries", "1",
                "--extractor-retries", "1",
                "--no-warnings",
                "--remote-components",
                "ejs:github",
                "--color",
                "never",
                playlist_flag,
                "--windows-filenames",
                "--progress-template",
                "download:ALT2|%(progress._percent)s|%(progress._speed_str)s|%(progress._eta_str)s|%(info.playlist_index)s|%(info.playlist_count)s|%(info.format_id)s",
                "--progress-template",
                "postprocess:ALT2PP|%(progress.status)s|%(progress.postprocessor)s",
                "--postprocessor-args",
                "ffmpeg:-progress pipe:2",
                "--print",
                "after_move:ALT2FILE|%(filepath,filename)s",
                "--print",
                "after_move:ALT2DONE|%(info.playlist_index)s|%(info.playlist_count)s",
                "--print-to-file",
                "after_move:%(filepath,filename)s",
            ])
            .arg(temp_output_file)
            .args(["-o", output_template, "-P"])
            .arg(work_dir);
        if is_playlist {
            command
                .arg("--ignore-errors")
                .arg("--download-archive")
                .arg(work_dir.join(".alt2-archive.txt"));
        }
        command
            .args(&option.args)
            .args(&self.extra_args)
            .arg("--")
            .arg(url);
        command
    }

    pub async fn probe(&self, url: &str) -> Result<MediaInfo, YtDlpError> {
        let url = normalize_media_url(url)?;
        let info = tokio::time::timeout(Duration::from_secs(90), async {
            // First enumerate only lightweight playlist entries. A normal -J
            // recursively extracts every entry's complete formats before it
            // emits JSON; even with --playlist-end that is needlessly costly
            // for large playlists. Enrich only the first 30 entries below.
            let out = self
                .command()
                .args([
                    "-J",
                    "--flat-playlist",
                    "--no-warnings",
                    "--ignore-errors",
                    "--playlist-end",
                    "30",
                    "--remote-components",
                    "ejs:github",
                ])
                .args(&self.extra_args)
                .arg("--")
                .arg(&url)
                .output()
                .await?;
            let mut info = parse_probe_output(out.status.success(), &out.stdout, &out.stderr)?;
            if !info.is_playlist() {
                // Flat mode does not affect a single media URL, but some
                // extractors may still return a transparent wrapper. Re-run
                // without flat mode if it contains no usable format metadata.
                if info.formats.is_empty() {
                    let detailed = self.probe_single(&url).await?;
                    return Ok::<MediaInfo, YtDlpError>(detailed);
                }
                return Ok::<MediaInfo, YtDlpError>(info);
            }

            let total = info.playlist_entry_count();
            let entries = std::mem::take(&mut info.entries);
            let mut enriched = vec![None; entries.len()];
            let mut tasks = tokio::task::JoinSet::new();
            let mut next = 0usize;
            let parallelism = 4usize;
            while next < entries.len() || !tasks.is_empty() {
                while next < entries.len() && tasks.len() < parallelism {
                    let index = next;
                    let entry = entries[index].clone();
                    next += 1;
                    let Some(entry_url) = playlist_entry_url(&entry) else {
                        enriched[index] = Some(entry);
                        continue;
                    };
                    let client = self.clone();
                    tasks.spawn(async move {
                        let result = client.probe_single(&entry_url).await;
                        (index, entry, result)
                    });
                }
                if let Some(Ok((index, flat, result))) = tasks.join_next().await {
                    let value = match result {
                        Ok(media) => {
                            let mut value = serde_json::to_value(media).unwrap_or(flat.clone());
                            // Keep the playlist's canonical entry URL and
                            // title if an extractor omits either field.
                            if value.get("title").is_none_or(serde_json::Value::is_null) {
                                if let Some(title) = flat.get("title") {
                                    value["title"] = title.clone();
                                }
                            }
                            value
                        }
                        Err(_) => flat,
                    };
                    enriched[index] = Some(value);
                }
            }
            info.entries = enriched.into_iter().flatten().collect();
            info.playlist_count = Some(total.max(info.entries.len()));
            Ok::<MediaInfo, YtDlpError>(info)
        })
        .await
        .map_err(|_| YtDlpError::Timeout)??;
        Ok(info)
    }

    /// Enumerate the complete flat playlist manifest for independent video
    /// downloads. Unlike `probe`, this intentionally has no 30-entry UI cap.
    pub async fn playlist_entries(&self, url: &str) -> Result<Vec<PlaylistEntry>, YtDlpError> {
        let (_control, mut receiver) = crate::control::DownloadControl::new();
        self.playlist_entries_controlled(url, &mut receiver).await
    }

    pub async fn playlist_entries_controlled(
        &self,
        url: &str,
        control: &mut watch::Receiver<DownloadCommand>,
    ) -> Result<Vec<PlaylistEntry>, YtDlpError> {
        self.playlist_entries_controlled_with_timeout(url, control, Duration::from_secs(180))
            .await
    }

    async fn playlist_entries_controlled_with_timeout(
        &self,
        url: &str,
        control: &mut watch::Receiver<DownloadCommand>,
        timeout: Duration,
    ) -> Result<Vec<PlaylistEntry>, YtDlpError> {
        let url = normalize_media_url(url)?;
        let initial_command = *control.borrow_and_update();
        match initial_command {
            DownloadCommand::Running => {}
            DownloadCommand::Paused => return Err(YtDlpError::Paused),
            DownloadCommand::Cancelled => return Err(YtDlpError::Cancelled),
        }
        let mut command = self.command();
        command
            .args([
                "-J",
                "--flat-playlist",
                "--no-warnings",
                "--ignore-errors",
                "--remote-components",
                "ejs:github",
            ])
            .args(&self.extra_args)
            .arg("--")
            .arg(&url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let process_job = ChildProcessJob::assign(&child)?;
        let mut stdout = child.stdout.take().expect("stdout piped");
        let mut stderr = child.stderr.take().expect("stderr piped");
        let stdout_task = tokio::spawn(async move {
            let mut bytes = Vec::new();
            let _ = stdout.read_to_end(&mut bytes).await;
            bytes
        });
        let stderr_task = tokio::spawn(async move {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes).await;
            bytes
        });
        let status = tokio::time::timeout(timeout, async {
            loop {
                tokio::select! {
                    status = child.wait() => break Ok(status?),
                    changed = control.changed() => {
                        if changed.is_err() {
                            let _ = child.kill().await;
                            let _ = child.wait().await;
                            return Err(YtDlpError::Cancelled);
                        }
                        let command = *control.borrow_and_update();
                        match command {
                            DownloadCommand::Running => {},
                            DownloadCommand::Paused => {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                                return Err(YtDlpError::Paused);
                            },
                            DownloadCommand::Cancelled => {
                                let _ = child.kill().await;
                                let _ = child.wait().await;
                                return Err(YtDlpError::Cancelled);
                            },
                        }
                    }
                }
            }
        })
        .await;
        let status = match status {
            Ok(Ok(status)) => status,
            Ok(Err(error)) => {
                // The pause/cancel branch has already terminated and reaped
                // the direct child. Closing the job handle also guarantees
                // that any yt-dlp descendants are gone before returning.
                drop(process_job);
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                return Err(error);
            }
            Err(_) => {
                // `timeout` drops its future, not the OS process. Explicitly
                // terminate the process tree and reap yt-dlp before releasing
                // the reader tasks so a timed-out enumeration cannot leak.
                let _ = child.kill().await;
                drop(process_job);
                let _ = child.wait().await;
                let _ = stdout_task.await;
                let _ = stderr_task.await;
                return Err(YtDlpError::Timeout);
            }
        };
        drop(process_job);
        let stdout = stdout_task.await.unwrap_or_default();
        let stderr = stderr_task.await.unwrap_or_default();
        let info = parse_probe_output(status.success(), &stdout, &stderr)?;
        if !info.is_playlist() {
            return Err(YtDlpError::Failed(
                "The selected URL did not resolve to a playlist".into(),
            ));
        }
        let entries = parse_playlist_entries(&info.entries);
        if entries.is_empty() {
            return Err(YtDlpError::Failed(
                "The playlist contains no downloadable entries".into(),
            ));
        }
        Ok(entries)
    }

    async fn probe_single(&self, url: &str) -> Result<MediaInfo, YtDlpError> {
        let out = self
            .command()
            .args([
                "-J",
                "--no-playlist",
                "--no-warnings",
                "--remote-components",
                "ejs:github",
            ])
            .args(&self.extra_args)
            .arg("--")
            .arg(url)
            .output()
            .await?;
        parse_probe_output(out.status.success(), &out.stdout, &out.stderr)
    }

    pub async fn update(&self) -> Result<String, YtDlpError> {
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(90),
            self.command().arg("--update").kill_on_drop(true).output(),
        )
        .await
        .map_err(|_| YtDlpError::Failed("yt-dlp update timed out after 90 seconds".into()))??;
        let output = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .trim()
        .to_string();
        if !out.status.success() {
            return Err(YtDlpError::Failed(if output.is_empty() {
                format!("yt-dlp güncellemesi başarısız oldu: {}", out.status)
            } else {
                output
            }));
        }
        Ok(output)
    }

    pub async fn download(
        &self,
        url: &str,
        out_dir: &Path,
        option: &QualityOption,
        on_progress: impl FnMut(Progress),
    ) -> Result<PathBuf, YtDlpError> {
        let (_control, mut receiver) = crate::control::DownloadControl::new();
        self.download_controlled(
            url,
            out_dir,
            option,
            DownloadJob {
                id: NEXT_YTDLP_JOB_ID.fetch_add(1, Ordering::Relaxed),
                is_playlist: false,
            },
            &mut receiver,
            on_progress,
        )
        .await
    }

    pub async fn download_playlist(
        &self,
        url: &str,
        out_dir: &Path,
        option: &QualityOption,
        on_progress: impl FnMut(Progress),
    ) -> Result<PathBuf, YtDlpError> {
        let (_control, mut receiver) = crate::control::DownloadControl::new();
        self.download_controlled(
            url,
            out_dir,
            option,
            DownloadJob {
                id: NEXT_YTDLP_JOB_ID.fetch_add(1, Ordering::Relaxed),
                is_playlist: true,
            },
            &mut receiver,
            on_progress,
        )
        .await
    }

    pub async fn download_controlled(
        &self,
        url: &str,
        out_dir: &Path,
        option: &QualityOption,
        job: DownloadJob,
        control: &mut watch::Receiver<DownloadCommand>,
        mut on_progress: impl FnMut(Progress),
    ) -> Result<PathBuf, YtDlpError> {
        let url = normalize_media_url(url)?;
        match *control.borrow_and_update() {
            DownloadCommand::Running => {}
            DownloadCommand::Paused => return Err(YtDlpError::Paused),
            DownloadCommand::Cancelled => return Err(YtDlpError::Cancelled),
        }
        tokio::fs::create_dir_all(out_dir).await?;
        let work_dir = out_dir.join(format!(".alt2-job-{}", job.id));
        tokio::fs::create_dir_all(&work_dir).await?;
        let temp_output_guard = TempPathGuard::new_in_temp_dir();
        let mut command = self.build_download_command(
            &url,
            &work_dir,
            temp_output_guard.path(),
            option,
            job.is_playlist,
        );
        let child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(error) => {
                let _ = tokio::fs::remove_dir_all(&work_dir).await;
                return Err(YtDlpError::Io(error));
            }
        };
        let process_job = match ChildProcessJob::assign(&child) {
            Ok(job) => job,
            Err(error) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                let _ = tokio::fs::remove_dir_all(&work_dir).await;
                return Err(YtDlpError::Io(error));
            }
        };

        let stdout = child.stdout.take().expect("stdout piped");
        let stderr = child.stderr.take().expect("stderr piped");

        let mut stdout_lines = BufReader::new(stdout).lines();
        let mut stderr_lines = BufReader::new(stderr).lines();
        let mut stdout_done = false;
        let mut stderr_done = false;
        let mut stderr_buf = String::new();
        let mut stdout_tail: Vec<String> = Vec::new();
        // Move each finished item out of the per-job staging directory as soon as
        // yt-dlp reports after_move. This keeps completed playlist entries safe
        // if a later entry is cancelled or fails.
        let mut output_path = None;
        while !stdout_done || !stderr_done {
            tokio::select! {
                line = stdout_lines.next_line(), if !stdout_done => match line? {
                    Some(line) => {
                        if stdout_tail.len() >= 64 {
                            stdout_tail.remove(0);
                        }
                        stdout_tail.push(line.clone());
                        if let Some(path) = parse_output_path(&line) {
                            if let Some(final_path) = move_completed_output(&path, &work_dir, out_dir).await? {
                                output_path.get_or_insert(final_path);
                            }
                        } else if let Some((playlist_index, playlist_count)) = parse_video_completed(&line) {
                            on_progress(Progress {
                                percent: 100.0,
                                speed: String::new(),
                                eta: String::new(),
                                playlist_index,
                                playlist_count,
                                format_id: None,
                                video_completed: true,
                                postprocessing: false,
                                postprocess_time_secs: None,
                            });
                        } else if let Some(status) = parse_postprocess_status(&line) {
                            let finished = status.eq_ignore_ascii_case("finished");
                            on_progress(Progress {
                                percent: 100.0,
                                speed: String::new(),
                                eta: String::new(),
                                playlist_index: None,
                                playlist_count: None,
                                format_id: None,
                                video_completed: finished,
                                postprocessing: !finished,
                                postprocess_time_secs: None,
                            });
                        } else if let Some(p) = Progress::parse(&line) {
                            on_progress(p);
                        }
                    }
                    None => stdout_done = true,
                },
                line = stderr_lines.next_line(), if !stderr_done => match line? {
                    Some(line) => {
                        if let Some(time_secs) = parse_ffmpeg_time_secs(&line) {
                            on_progress(Progress {
                                percent: 100.0,
                                speed: String::new(),
                                eta: String::new(),
                                playlist_index: None,
                                playlist_count: None,
                                format_id: None,
                                video_completed: false,
                                postprocessing: true,
                                postprocess_time_secs: Some(time_secs),
                            });
                        } else {
                            if stderr_buf.len() < 32 * 1024 {
                                if !stderr_buf.is_empty() {
                                    stderr_buf.push('\n');
                                }
                                stderr_buf.push_str(&line);
                            }
                        }
                    }
                    None => stderr_done = true,
                },
                changed = control.changed() => {
                    let command = if changed.is_err() { DownloadCommand::Cancelled } else { *control.borrow_and_update() };
                    match command {
                        DownloadCommand::Running => {},
                        DownloadCommand::Paused | DownloadCommand::Cancelled => {
                            let _ = child.kill().await;
                            drop(process_job);
                            let _ = child.wait().await;
                            if command == DownloadCommand::Cancelled {
                                let _ = tokio::fs::remove_dir_all(&work_dir).await;
                                return Err(YtDlpError::Cancelled);
                            }
                            return Err(YtDlpError::Paused);
                        }
                    }
                }
            }
        }

        let status = child.wait().await?;
        drop(process_job);
        let stderr = stderr_buf;
        if !status.success() {
            let stderr = stderr.trim();
            return Err(YtDlpError::Failed(if stderr.is_empty() {
                format!("yt-dlp exited with status {status}")
            } else {
                stderr.to_string()
            }));
        }
        // Playlist mode uses --ignore-errors so yt-dlp can keep downloading
        // later entries. It may still exit successfully after skipping a
        // failed entry; do not report the whole playlist as completed in that
        // case. Already published media remains in the output directory and
        // the per-job archive/staging data is retained for a retry.
        if job.is_playlist && contains_download_error(&stderr) {
            return Err(YtDlpError::Failed(stderr.trim().to_string()));
        }
        if output_path.is_none() {
            if let Some(resolved) =
                resolve_output_path(temp_output_guard.path(), &stdout_tail, &work_dir, out_dir)
            {
                if let Some(moved) = move_completed_output(&resolved, &work_dir, out_dir).await? {
                    output_path = Some(moved);
                } else if resolved.is_file() {
                    output_path = Some(resolved);
                }
            }
        }
        let Some(final_path) = output_path else {
            let temp_preview = std::fs::read(temp_output_guard.path())
                .map(|b| String::from_utf8_lossy(&b).trim().to_string())
                .unwrap_or_else(|_| "<empty>".to_string());
            let stdout_preview = stdout_tail
                .iter()
                .rev()
                .take(4)
                .rev()
                .cloned()
                .collect::<Vec<_>>()
                .join(" | ");
            let stderr_preview = stderr
                .lines()
                .rev()
                .take(3)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
                .join(" | ");
            let diag = format!(
                "print-to-file=[{temp_preview}]; stdout=[{stdout_preview}]; stderr=[{stderr_preview}]"
            );
            let _ = tokio::fs::remove_dir_all(&work_dir).await;
            return Err(YtDlpError::MissingOutputPath(diag));
        };
        // Move any remaining auxiliary output files (for example subtitles or
        // metadata sidecars) without touching already-published completed media.
        let mut entries = tokio::fs::read_dir(&work_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            if !entry.file_type().await?.is_file() {
                continue;
            }
            let source = entry.path();
            let filename = source
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if filename == ".alt2-archive.txt"
                || filename.ends_with(".part")
                || filename.ends_with(".ytdl")
            {
                continue;
            }
            let target = unique_output_path(out_dir, &filename);
            tokio::fs::rename(&source, target.as_path()).await?;
            drop(target);
        }
        let _ = tokio::fs::remove_dir_all(&work_dir).await;
        Ok(final_path)
    }
}

fn parse_probe_output(
    status_success: bool,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<MediaInfo, YtDlpError> {
    let parsed = serde_json::from_slice::<MediaInfo>(stdout);
    match parsed {
        Ok(info) => {
            if status_success
                || (info.is_playlist() && info.entries.iter().any(|entry| !entry.is_null()))
            {
                Ok(info)
            } else {
                let stderr = String::from_utf8_lossy(stderr).trim().to_string();
                Err(YtDlpError::Failed(if stderr.is_empty() {
                    "yt-dlp could not extract usable media information".into()
                } else {
                    stderr
                }))
            }
        }
        Err(_) if !status_success => {
            let stderr = String::from_utf8_lossy(stderr).trim().to_string();
            Err(YtDlpError::Failed(if stderr.is_empty() {
                "yt-dlp could not extract usable media information".into()
            } else {
                stderr
            }))
        }
        Err(error) => Err(YtDlpError::Parse(error)),
    }
}

/// Builds high-quality 2-pass palettegen/paletteuse `ffmpeg` arguments for
/// converting an MP4/WebM animation into a real looping `.gif`.
pub fn build_gif_ffmpeg_args(
    input: &Path,
    output: &Path,
    source_fps: Option<f64>,
) -> Vec<String> {
    let target_fps = source_fps
        .filter(|f| f.is_finite() && *f > 0.0)
        .unwrap_or(15.0)
        .clamp(10.0, 24.0)
        .round() as u32;
    let filter_graph = format!(
        "fps={target_fps},scale='min(720,iw)':-1:flags=lanczos,split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=bayer:bayer_scale=5:diff_mode=rectangle"
    );
    vec![
        "-y".into(),
        "-i".into(),
        input.to_string_lossy().into_owned(),
        "-vf".into(),
        filter_graph,
        "-loop".into(),
        "0".into(),
        "-progress".into(),
        "pipe:2".into(),
        "-nostats".into(),
        output.to_string_lossy().into_owned(),
    ]
}

/// Converts a downloaded `.mp4`/`.webm` animation into a high-quality `.gif` using
/// `ffmpeg` palettegen+paletteuse, reporting live conversion progress (`0.0..=1.0`)
/// and deleting the source video only after the `.gif` is verified on disk.
pub async fn convert_to_gif(
    ffmpeg_bin: Option<&Path>,
    input: &Path,
    source_fps: Option<f64>,
    duration_secs: Option<f64>,
    control: &mut watch::Receiver<DownloadCommand>,
    mut on_progress: impl FnMut(f32),
) -> Result<PathBuf, YtDlpError> {
    match *control.borrow_and_update() {
        DownloadCommand::Running => {}
        DownloadCommand::Paused => return Err(YtDlpError::Paused),
        DownloadCommand::Cancelled => return Err(YtDlpError::Cancelled),
    }

    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let target_reservation = unique_output_path(parent, &format!("{stem}.gif"));
    let output_path = target_reservation.as_path().to_path_buf();

    let bin = ffmpeg_bin.unwrap_or_else(|| Path::new("ffmpeg"));
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null())
        .kill_on_drop(true)
        .args(build_gif_ffmpeg_args(input, &output_path, source_fps))
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let mut child = cmd.spawn().map_err(YtDlpError::Io)?;
    let process_job = match ChildProcessJob::assign(&child) {
        Ok(job) => job,
        Err(error) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = tokio::fs::remove_file(&output_path).await;
            return Err(YtDlpError::Io(error));
        }
    };

    let stderr = child.stderr.take().expect("stderr piped");
    let mut stderr_lines = BufReader::new(stderr).lines();
    let mut stderr_buf = String::new();
    let total_dur = duration_secs.filter(|d| d.is_finite() && *d > 0.0);

    loop {
        tokio::select! {
            line = stderr_lines.next_line() => match line? {
                Some(line) => {
                    if let Some(secs) = parse_ffmpeg_time_secs(&line) {
                        if let Some(total) = total_dur {
                            let ratio = ((secs / total) as f32).clamp(0.05, 0.99);
                            on_progress(ratio);
                        }
                    } else if stderr_buf.len() < 16 * 1024 {
                        if !stderr_buf.is_empty() {
                            stderr_buf.push('\n');
                        }
                        stderr_buf.push_str(&line);
                    }
                }
                None => break,
            },
            changed = control.changed() => {
                let command = if changed.is_err() {
                    DownloadCommand::Cancelled
                } else {
                    *control.borrow_and_update()
                };
                if command != DownloadCommand::Running {
                    let _ = child.kill().await;
                    drop(process_job);
                    let _ = child.wait().await;
                    let _ = tokio::fs::remove_file(&output_path).await;
                    return Err(if command == DownloadCommand::Paused {
                        YtDlpError::Paused
                    } else {
                        YtDlpError::Cancelled
                    });
                }
            }
        }
    }

    let status = child.wait().await?;
    drop(process_job);

    if !status.success() {
        let _ = tokio::fs::remove_file(&output_path).await;
        let msg = stderr_buf.trim();
        return Err(YtDlpError::Failed(if msg.is_empty() {
            format!("ffmpeg GIF conversion failed with status {status}")
        } else {
            format!("ffmpeg GIF conversion failed: {msg}")
        }));
    }

    let valid_gif = tokio::fs::metadata(&output_path)
        .await
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false);
    if !valid_gif {
        let _ = tokio::fs::remove_file(&output_path).await;
        return Err(YtDlpError::Failed(
            "ffmpeg finished but produced an empty GIF file".into(),
        ));
    }

    // Verified non-empty GIF on disk: remove intermediate MP4/WebM
    let _ = tokio::fs::remove_file(input).await;
    on_progress(1.0);
    Ok(target_reservation.into_path())
}

/// Remove a paused yt-dlp job's private staging directory after explicit cancel.
/// Completed media is published outside this directory as soon as each item finishes.
pub async fn cleanup_ytdlp_job(out_dir: &Path, job_id: u64) {
    let work_dir = out_dir.join(format!(".alt2-job-{job_id}"));
    let _ = tokio::fs::remove_dir_all(work_dir).await;
}

async fn move_completed_output(
    reported_path: &Path,
    work_dir: &Path,
    out_dir: &Path,
) -> Result<Option<PathBuf>, YtDlpError> {
    let source = if reported_path.is_absolute() {
        reported_path.to_path_buf()
    } else {
        work_dir.join(reported_path)
    };
    // yt-dlp is only allowed to publish files from this job's private staging
    // directory; this also avoids accidentally moving an unrelated path.
    if !tokio::fs::try_exists(&source).await? {
        return Ok(None);
    }
    let source = tokio::fs::canonicalize(&source).await?;
    let canonical_work_dir = tokio::fs::canonicalize(work_dir).await?;
    if !source.starts_with(canonical_work_dir) {
        return Ok(None);
    }
    let metadata = tokio::fs::metadata(&source).await?;
    if !metadata.is_file() {
        return Ok(None);
    }
    let filename = source
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let target = unique_output_path(out_dir, &filename);
    tokio::fs::rename(&source, target.as_path()).await?;
    Ok(Some(target.into_path()))
}

struct OutputPathReservation {
    path: PathBuf,
    key: String,
}

impl OutputPathReservation {
    fn as_path(&self) -> &Path {
        &self.path
    }

    fn into_path(self) -> PathBuf {
        self.path.clone()
    }
}

impl Drop for OutputPathReservation {
    fn drop(&mut self) {
        RESERVED_OUTPUT_PATHS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key);
    }
}

fn unique_output_path(directory: &Path, filename: &str) -> OutputPathReservation {
    let mut reserved = RESERVED_OUTPUT_PATHS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let candidate = directory.join(filename);
    if !candidate.exists() {
        let key = output_path_key(&candidate);
        if reserved.insert(key.clone()) {
            return OutputPathReservation {
                path: candidate,
                key,
            };
        }
    }
    let path = Path::new(filename);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path.extension().map(|value| value.to_string_lossy());
    for index in 1_u64.. {
        let name = match &extension {
            Some(extension) => format!("{stem} ({index}).{extension}"),
            None => format!("{stem} ({index})"),
        };
        let candidate = directory.join(name);
        if !candidate.exists() {
            let key = output_path_key(&candidate);
            if reserved.insert(key.clone()) {
                return OutputPathReservation {
                    path: candidate,
                    key,
                };
            }
        }
    }
    unreachable!()
}

fn output_path_key(path: &Path) -> String {
    let value = path.to_string_lossy();
    #[cfg(windows)]
    {
        value.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        value.into_owned()
    }
}

fn playlist_flag(is_playlist: bool) -> &'static str {
    if is_playlist {
        "--yes-playlist"
    } else {
        "--no-playlist"
    }
}

#[cfg(test)]
mod tests {
    use super::{
        cleanup_ytdlp_job, contains_download_error, move_completed_output, normalize_media_url,
        parse_output_path, parse_playlist_entries, parse_probe_output, parse_video_completed,
        playlist_flag, quality_options, unique_output_path, Format, MediaInfo, Progress, YtDlp,
        YtDlpError,
    };
    use crate::control::DownloadControl;
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn retries_transient_ytdlp_errors_but_not_permanent_http_errors() {
        use super::YtDlpError;

        assert!(
            YtDlpError::Failed("ERROR: HTTP Error 503: Service Unavailable".into()).is_retryable()
        );
        assert!(YtDlpError::Failed("ERROR: The read operation timed out".into()).is_retryable());
        assert!(!YtDlpError::Failed("ERROR: HTTP Error 404: Not Found".into()).is_retryable());
        assert!(!YtDlpError::Failed("ERROR: HTTP Error 403: Forbidden".into()).is_retryable());
    }

    #[tokio::test]
    async fn publishes_completed_playlist_item_before_job_finishes() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("alt2-ytdlp-publish-{unique}"));
        let work = root.join(".alt2-job-7");
        let output = root.join("downloads");
        tokio::fs::create_dir_all(&work).await.unwrap();
        tokio::fs::create_dir_all(&output).await.unwrap();
        let completed = work.join("first [abc].mp4");
        tokio::fs::write(&completed, b"complete").await.unwrap();

        let published = move_completed_output(&completed, &work, &output)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(tokio::fs::read(&published).await.unwrap(), b"complete");
        assert!(!completed.exists());

        // A later cancellation may remove the staging directory, but not the
        // already completed playlist item.
        tokio::fs::remove_dir_all(&work).await.unwrap();
        assert_eq!(tokio::fs::read(&published).await.unwrap(), b"complete");
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn refuses_to_publish_paths_outside_the_job_staging_directory() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("alt2-ytdlp-boundary-{unique}"));
        let work = root.join("work");
        let output = root.join("output");
        tokio::fs::create_dir_all(&work).await.unwrap();
        tokio::fs::create_dir_all(&output).await.unwrap();
        let outside = root.join("outside.mp4");
        tokio::fs::write(&outside, b"keep").await.unwrap();

        assert!(move_completed_output(&outside, &work, &output)
            .await
            .unwrap()
            .is_none());
        assert_eq!(tokio::fs::read(&outside).await.unwrap(), b"keep");
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn explicit_cancel_cleanup_removes_paused_staging_but_preserves_published_items() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("alt2-ytdlp-cancel-{unique}"));
        let work = root.join(".alt2-job-11");
        let published = root.join("first [abc].mp4");
        tokio::fs::create_dir_all(&work).await.unwrap();
        tokio::fs::write(work.join("second [def].mp4.part"), b"partial")
            .await
            .unwrap();
        tokio::fs::write(&published, b"complete").await.unwrap();

        cleanup_ytdlp_job(&root, 11).await;

        assert!(!work.exists());
        assert_eq!(tokio::fs::read(published).await.unwrap(), b"complete");
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[test]
    fn parses_numeric_download_progress_template() {
        let progress = Progress::parse("ALT2|12.5|1.2MiB/s|00:03").unwrap();
        assert_eq!(progress.percent, 12.5);
        assert_eq!(progress.speed, "1.2MiB/s");
        assert_eq!(progress.eta, "00:03");
        assert_eq!(progress.playlist_index, None);
        assert_eq!(progress.playlist_count, None);
        assert_eq!(progress.format_id, None);
        assert!(!progress.video_completed);
    }

    #[test]
    fn calculates_aggregate_playlist_progress_from_current_entry() {
        let progress = Progress::parse("ALT2|50|1MiB/s|00:10|3|5").unwrap();
        assert_eq!(progress.playlist_index, Some(3));
        assert_eq!(progress.playlist_count, Some(5));
        assert_eq!(progress.overall_percent(), Some(50.0));
    }

    #[test]
    fn ignores_invalid_playlist_progress_metadata() {
        let progress = Progress::parse("ALT2|50|1MiB/s|00:10|NA|NA").unwrap();
        assert_eq!(progress.overall_percent(), None);
        let invalid = Progress::parse("ALT2|50|1MiB/s|00:10|6|5").unwrap();
        assert_eq!(invalid.overall_percent(), None);
    }

    #[test]
    fn uses_probe_playlist_count_when_ytdlp_progress_count_is_unavailable() {
        let progress = Progress::parse("ALT2|50|1MiB/s|00:10|2|NA|140").unwrap();
        assert_eq!(progress.overall_percent(), None);
        assert_eq!(progress.overall_percent_for(4), Some(37.5));
        assert_eq!(progress.format_id.as_deref(), Some("140"));
    }

    #[test]
    fn parses_live_ytdlp_progress_and_completion_markers() {
        let progress =
            Progress::parse("ALT2|0.4575943229704306| 106.85KiB/s|00:02|1|NA|395").unwrap();
        assert!((progress.percent - 0.457_594_3).abs() < 0.00001);
        assert_eq!(progress.playlist_index, Some(1));
        assert_eq!(progress.playlist_count, None);
        assert_eq!(progress.format_id.as_deref(), Some("395"));
        assert_eq!(parse_video_completed("ALT2DONE|NA|NA"), Some((None, None)));
    }

    #[test]
    fn parses_completed_playlist_entry_marker() {
        assert_eq!(
            parse_video_completed("ALT2DONE|3|NA"),
            Some((Some(3), None))
        );
        assert_eq!(parse_video_completed("some output"), None);
    }

    #[test]
    fn treats_ignored_playlist_item_errors_as_incomplete_downloads() {
        assert!(contains_download_error(
            "WARNING: extractor notice\nERROR: [youtube] unavailable video"
        ));
        assert!(!contains_download_error(
            "WARNING: extractor notice\n[download] 100% of 1.00MiB"
        ));
        assert!(!contains_download_error(""));
    }

    #[test]
    fn parses_yt_dlp_output_path() {
        let path = r"ALT2FILE|C:\Users\user\Downloads\video.mp4";
        assert_eq!(
            parse_output_path(path),
            Some(PathBuf::from(r"C:\Users\user\Downloads\video.mp4"))
        );
    }

    #[test]
    fn ignores_unrelated_and_empty_output_lines() {
        assert_eq!(parse_output_path("some yt-dlp output"), None);
        assert_eq!(parse_output_path("ALT2FILE|"), None);
    }

    #[test]
    fn reads_thumbnail_url_when_available_and_allows_it_to_be_missing() {
        let with_thumbnail: MediaInfo =
            serde_json::from_str(r#"{"thumbnail":"https://example.com/thumb.jpg"}"#).unwrap();
        let without_thumbnail: MediaInfo = serde_json::from_str("{}").unwrap();

        assert_eq!(
            with_thumbnail.thumbnail.as_deref(),
            Some("https://example.com/thumb.jpg")
        );
        assert_eq!(without_thumbnail.thumbnail, None);
    }

    #[test]
    fn identifies_playlist_metadata_from_flat_probe_results() {
        let playlist: MediaInfo = serde_json::from_str(
            r#"{"_type":"playlist","entries":[{"id":"one"},null,{"id":"two"}]}"#,
        )
        .unwrap();
        let video: MediaInfo = serde_json::from_str(r#"{"_type":"video","id":"one"}"#).unwrap();

        assert!(playlist.is_playlist());
        assert_eq!(playlist.playlist_entry_count(), 3);
        assert!(!video.is_playlist());
    }

    #[test]
    fn keeps_total_playlist_count_when_only_the_first_thirty_entries_are_probed() {
        let playlist: MediaInfo = serde_json::from_str(
            r#"{"_type":"playlist","playlist_count":6131,"entries":[{"id":"one"},{"id":"two"}]}"#,
        )
        .unwrap();
        assert_eq!(playlist.entries.len(), 2);
        assert_eq!(playlist.playlist_entry_count(), 6131);
    }

    #[test]
    fn full_playlist_manifest_keeps_stable_indices_and_skips_unresolvable_entries() {
        let entries = vec![
            serde_json::json!({"title":"First","url":"https://example.com/one"}),
            serde_json::Value::Null,
            serde_json::json!({"title":"Second","ie_key":"Youtube","id":"two"}),
        ];
        let parsed = parse_playlist_entries(&entries);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].index, 1);
        assert_eq!(parsed[0].title, "First");
        assert_eq!(parsed[0].url, "https://example.com/one");
        assert_eq!(parsed[1].index, 3);
        assert_eq!(parsed[1].title, "Second");
        assert_eq!(parsed[1].url, "https://www.youtube.com/watch?v=two");
    }

    #[tokio::test]
    async fn controlled_playlist_enumeration_honors_pause_and_cancel_before_spawning() {
        use crate::control::{DownloadCommand, DownloadControl};

        let (paused, mut paused_rx) = DownloadControl::new();
        paused.command(DownloadCommand::Paused);
        assert!(matches!(
            YtDlp::default()
                .playlist_entries_controlled("https://example.com/playlist", &mut paused_rx)
                .await,
            Err(super::YtDlpError::Paused)
        ));

        let (cancelled, mut cancelled_rx) = DownloadControl::new();
        cancelled.command(DownloadCommand::Cancelled);
        assert!(matches!(
            YtDlp::default()
                .playlist_entries_controlled("https://example.com/playlist", &mut cancelled_rx)
                .await,
            Err(super::YtDlpError::Cancelled)
        ));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn timed_out_playlist_enumeration_terminates_and_reaps_fake_process() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-ytdlp-timeout-{unique}"));
        std::fs::create_dir_all(&directory).unwrap();
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("fake_ytdlp.rs");
        let fake = directory.join("fake-ytdlp.exe");
        let compile = std::process::Command::new("rustc")
            .args(["--edition=2021", "-O"])
            .arg(fixture)
            .arg("-o")
            .arg(&fake)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "fake yt-dlp compilation failed: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let pid_file = directory.join("fake.pid");
        let mut yt = YtDlp::new(fake);
        yt.extra_args.extend([
            "--fake-enumeration-sleep-ms=5000".into(),
            format!("--fake-pid-file={}", pid_file.display()),
        ]);
        let (_control, mut receiver) = DownloadControl::new();
        let result = yt
            .playlist_entries_controlled_with_timeout(
                "https://example.com/playlist",
                &mut receiver,
                Duration::from_millis(100),
            )
            .await;
        assert!(matches!(result, Err(YtDlpError::Timeout)));
        let pid = std::fs::read_to_string(&pid_file)
            .unwrap()
            .parse::<u32>()
            .unwrap();
        let process = unsafe {
            windows_sys::Win32::System::Threading::OpenProcess(
                windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if !process.is_null() {
            let mut exit_code = 259_u32; // STILL_ACTIVE
            let queried = unsafe {
                windows_sys::Win32::System::Threading::GetExitCodeProcess(process, &mut exit_code)
            };
            unsafe { windows_sys::Win32::Foundation::CloseHandle(process) };
            assert_ne!(queried, 0, "could not query fake yt-dlp process state");
            assert_ne!(
                exit_code, 259,
                "timed-out fake yt-dlp process is still alive"
            );
        }
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn resolves_flat_youtube_entries_without_per_entry_format_payloads() {
        let entry = serde_json::json!({"id":"dQw4w9WgXcQ", "ie_key":"Youtube", "title":"Clip"});
        assert_eq!(
            super::playlist_entry_url(&entry).as_deref(),
            Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ")
        );
        let absolute = serde_json::json!({"id":"x", "url":"https://example.test/video"});
        assert_eq!(
            super::playlist_entry_url(&absolute).as_deref(),
            Some("https://example.test/video")
        );
        let unsafe_id = serde_json::json!({"id":"../private", "ie_key":"Youtube"});
        assert_eq!(super::playlist_entry_url(&unsafe_id), None);
    }

    #[test]
    fn accepts_ytdlp_n_entries_as_total_playlist_count() {
        let playlist: MediaInfo = serde_json::from_str(
            r#"{"_type":"playlist","n_entries":6131,"entries":[{"id":"one"}]}"#,
        )
        .unwrap();
        assert_eq!(playlist.playlist_entry_count(), 6131);
    }

    #[test]
    fn accepts_valid_partial_playlist_json_when_ytdlp_reports_item_errors() {
        let json = br#"{"_type":"playlist","playlist_count":3,"entries":[{"id":"available","title":"Available clip","url":"https://www.youtube.com/watch?v=available","formats":[{"format_id":"18","height":720,"vcodec":"avc1","acodec":"mp4a"}]},null,null]}"#;
        let info =
            parse_probe_output(false, json, b"ERROR: two playlist items are unavailable").unwrap();

        assert!(info.is_playlist());
        assert_eq!(info.playlist_entry_count(), 3);
        assert_eq!(
            info.entries.iter().filter(|entry| !entry.is_null()).count(),
            1
        );
    }

    #[test]
    fn does_not_accept_non_playlist_json_after_a_failed_probe() {
        let json = br#"{"_type":"video","id":"video","title":"Video"}"#;
        let result = parse_probe_output(false, json, b"ERROR: extraction failed");
        assert!(matches!(result, Err(super::YtDlpError::Failed(_))));
    }

    #[test]
    fn chooses_playlist_or_single_video_download_mode() {
        assert_eq!(playlist_flag(true), "--yes-playlist");
        assert_eq!(playlist_flag(false), "--no-playlist");
    }

    #[test]
    fn concurrent_output_name_reservations_do_not_choose_the_same_path() {
        let directory = std::env::temp_dir();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let filename = format!("alt2-collision-test-{unique}.mp4");
        let reservations = (0..32)
            .map(|_| unique_output_path(&directory, &filename))
            .collect::<Vec<_>>();
        let paths = reservations
            .iter()
            .map(|reservation| reservation.as_path().to_path_buf())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(paths.len(), 32);
        assert_eq!(reservations[0].as_path(), directory.join(&filename));
        let different = unique_output_path(&directory, "alt2-different-name.mp4");
        assert_eq!(
            different.as_path(),
            directory.join("alt2-different-name.mp4")
        );
    }

    #[test]
    fn probe_metadata_keeps_real_format_and_entry_details() {
        let info: MediaInfo = serde_json::from_str(
            r#"{
                "title":"Collection",
                "_type":"playlist",
                "webpage_url":"https://example.test/collection",
                "entries":[{
                    "id":"clip-1",
                    "title":"Clip one",
                    "webpage_url":"https://example.test/clip-1",
                    "formats":[{
                        "format_id":"137",
                        "ext":"mp4",
                        "height":1080,
                        "width":1920,
                        "fps":60,
                        "vcodec":"avc1",
                        "acodec":"none",
                        "tbr":4500.5,
                        "filesize_approx":12345678,
                        "format_note":"1080p60"
                    }]
                }]
            }"#,
        )
        .unwrap();

        assert_eq!(
            info.webpage_url.as_deref(),
            Some("https://example.test/collection")
        );
        assert_eq!(info.entries.len(), 1);
        let entry: MediaInfo = serde_json::from_value(info.entries[0].clone()).unwrap();
        assert_eq!(entry.title.as_deref(), Some("Clip one"));
        assert_eq!(
            entry.webpage_url.as_deref(),
            Some("https://example.test/clip-1")
        );
        assert_eq!(entry.formats[0].width, Some(1920));
        assert_eq!(entry.formats[0].fps, Some(60.0));
        assert_eq!(entry.formats[0].filesize_approx, Some(12_345_678));
        assert_eq!(entry.formats[0].format_note.as_deref(), Some("1080p60"));
    }

    #[test]
    fn quality_options_reflect_only_real_video_resolutions_and_pair_audio() {
        let info = MediaInfo {
            id: None,
            title: None,
            uploader: None,
            duration: None,
            ext: None,
            thumbnail: None,
            kind: None,
            webpage_url: None,
            original_url: None,
            url: None,
            extractor: None,
            channel: None,
            formats: vec![
                Format {
                    format_id: Some("399".into()),
                    ext: Some("mp4".into()),
                    height: Some(2160),
                    width: Some(3840),
                    fps: Some(60.0),
                    vcodec: Some("av01".into()),
                    acodec: Some("none".into()),
                    tbr: Some(18_000.0),
                    abr: None,
                    filesize: None,
                    filesize_approx: None,
                    format_note: Some("2160p60".into()),
                    dynamic_range: Some("HDR10".into()),
                    url: None,
                },
                Format {
                    format_id: Some("140".into()),
                    ext: Some("m4a".into()),
                    height: None,
                    width: None,
                    fps: None,
                    vcodec: Some("none".into()),
                    acodec: Some("mp4a.40.2".into()),
                    tbr: Some(128.0),
                    abr: Some(128.0),
                    filesize: None,
                    filesize_approx: None,
                    format_note: None,
                    dynamic_range: None,
                    url: None,
                },
                Format {
                    format_id: Some("137".into()),
                    ext: Some("mp4".into()),
                    height: Some(1080),
                    width: Some(1920),
                    fps: Some(30.0),
                    vcodec: Some("avc1".into()),
                    acodec: Some("none".into()),
                    tbr: Some(4500.0),
                    abr: None,
                    filesize: None,
                    filesize_approx: None,
                    format_note: None,
                    dynamic_range: None,
                    url: None,
                },
            ],
            entries: Vec::new(),
            playlist_count: None,
        };

        let options = quality_options(&info);
        assert_eq!(options[0].label, "En iyi kalite (otomatik)");
        assert!(options.iter().any(|option| option.label == "2160p60 (mp4)"));
        assert!(options.iter().any(|option| option.label == "1080p (mp4)"));
        assert!(!options.iter().any(|option| option.label == "128p (mp4)"));
        assert!(options[0]
            .args
            .windows(2)
            .any(|args| args == ["-f", "bv+ba/b"]));
    }

    #[test]
    fn media_urls_are_normalized_and_reject_credentials_or_non_http_schemes() {
        assert_eq!(
            normalize_media_url("youtu.be/dQw4w9WgXcQ").unwrap(),
            "https://youtu.be/dQw4w9WgXcQ"
        );
        assert!(normalize_media_url("file:///C:/private.txt").is_err());
        assert!(normalize_media_url("https://user:pass@example.com/video").is_err());
        assert!(normalize_media_url("https://example.com/a b").is_err());
    }

    #[test]
    fn explicit_javascript_runtime_is_passed_as_a_single_argument() {
        let mut yt = YtDlp::new("yt-dlp");
        yt.js_runtime = Some(PathBuf::from(r"C:\Program Files\Deno\deno.exe"));
        let args = yt
            .command()
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            args,
            vec!["--js-runtimes", r"deno:C:\Program Files\Deno\deno.exe"]
        );
    }

    #[tokio::test]
    #[ignore = "requires network access and a current yt-dlp installation"]
    async fn live_primary_extractors_return_real_format_metadata() {
        let yt = super::YtDlp::default();
        for (source, url) in [
            ("YouTube", "https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            (
                "X",
                "https://x.com/historyinmemes/status/1790637656616943991",
            ),
            (
                "Pinterest",
                "https://www.pinterest.com/pin/664281013778109217/",
            ),
        ] {
            let info = yt
                .probe(url)
                .await
                .unwrap_or_else(|error| panic!("{source} probe failed: {error}"));
            assert!(
                !info.formats.is_empty(),
                "{source} probe returned no actual formats"
            );
            let max_height = info.formats.iter().filter_map(|format| format.height).max();
            println!(
                "{source}: title={:?}, formats={}, max_height={max_height:?}",
                info.title,
                info.formats.len()
            );
        }
    }

    #[test]
    fn download_options_builds_expected_ytdlp_arguments() {
        let opts = super::DownloadOptions {
            is_audio_only: true,
            audio_format: "mp3".into(),
            video_container: "mkv".into(),
            embed_metadata: true,
            embed_subtitles: true,
            cookies_from_browser: Some("Chrome".into()),
            speed_limit: Some("5M".into()),
            extra_args: super::parse_extra_args_str(
                r#"--sponsorblock-remove all --user-agent "My Agent""#,
            ),
        };
        assert_eq!(
            opts.to_ytdlp_args(),
            vec![
                "--embed-metadata",
                "--embed-thumbnail",
                "--embed-subs",
                "--cookies-from-browser",
                "chrome",
                "--limit-rate",
                "5M",
                "--sponsorblock-remove",
                "all",
                "--user-agent",
                "My Agent",
            ]
        );
    }

    #[test]
    fn download_options_skips_embed_thumbnail_for_wav_only() {
        let wav_opts = super::DownloadOptions {
            is_audio_only: true,
            audio_format: "wav".into(),
            embed_metadata: true,
            ..Default::default()
        };
        let wav_args = wav_opts.to_ytdlp_args();
        assert!(wav_args.contains(&"--embed-metadata".to_string()));
        assert!(!wav_args.contains(&"--embed-thumbnail".to_string()));

        for fmt in ["mp3", "flac", "m4a", "opus"] {
            let opts = super::DownloadOptions {
                is_audio_only: true,
                audio_format: fmt.into(),
                embed_metadata: true,
                ..Default::default()
            };
            let args = opts.to_ytdlp_args();
            assert!(
                args.contains(&"--embed-thumbnail".to_string()),
                "expected --embed-thumbnail for {fmt}"
            );
        }
    }

    #[test]
    fn parse_extra_args_handles_quotes_and_empty_input() {
        assert!(super::parse_extra_args_str("   ").is_empty());
        assert_eq!(
            super::parse_extra_args_str(r#"--proxy "http://127.0.0.1:8080" '--retries' 3"#),
            vec!["--proxy", "http://127.0.0.1:8080", "--retries", "3"]
        );
    }

    fn temp_test_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "alt2-ytdlp-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolve_output_path_reads_single_stream_twitter_gif_from_print_to_file() {
        let dir = temp_test_dir("twitter-gif");
        let work_dir = dir.join(".alt2-job-1");
        std::fs::create_dir_all(&work_dir).unwrap();
        let gif_mp4 = work_dir.join("twitter_gif_12345.mp4");
        std::fs::write(&gif_mp4, b"mp4bytes").unwrap();

        let temp_out = dir.join("out.txt");
        std::fs::write(&temp_out, format!("{}\r\n", gif_mp4.display())).unwrap();

        let resolved = super::resolve_output_path(&temp_out, &[], &work_dir, &dir);
        assert_eq!(resolved.as_deref(), Some(gif_mp4.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_output_path_handles_emoji_and_turkish_utf8_filenames() {
        let dir = temp_test_dir("utf8-emoji");
        let work_dir = dir.join(".alt2-job-2");
        std::fs::create_dir_all(&work_dir).unwrap();
        let unicode_file = work_dir.join("🔥 Güzel Şarkı Çağrı 🎬.mp4");
        std::fs::write(&unicode_file, b"video").unwrap();

        let temp_out = dir.join("out_utf8.txt");
        std::fs::write(&temp_out, format!("\"{}\"\n", unicode_file.display())).unwrap();

        let resolved = super::resolve_output_path(&temp_out, &[], &work_dir, &dir);
        assert_eq!(resolved.as_deref(), Some(unicode_file.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_output_path_falls_back_to_stdout_destination_and_already_downloaded() {
        let dir = temp_test_dir("stdout-fallback");
        let work_dir = dir.join(".alt2-job-3");
        std::fs::create_dir_all(&work_dir).unwrap();
        let existing = dir.join("already_there.mp4");
        std::fs::write(&existing, b"cached").unwrap();

        let missing_temp = dir.join("empty.txt");
        let stdout_already = vec![format!(
            "[download] {} has already been downloaded",
            existing.display()
        )];
        assert_eq!(
            super::resolve_output_path(&missing_temp, &stdout_already, &work_dir, &dir).as_deref(),
            Some(existing.as_path())
        );

        let dest_file = work_dir.join("single_stream.mp4");
        std::fs::write(&dest_file, b"fresh").unwrap();
        let stdout_dest = vec![format!("[download] Destination: {}", dest_file.display())];
        assert_eq!(
            super::resolve_output_path(&missing_temp, &stdout_dest, &work_dir, &dir).as_deref(),
            Some(dest_file.as_path())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_output_path_filters_na_blank_lines_and_picks_last_valid_media() {
        let dir = temp_test_dir("multi-media");
        let work_dir = dir.join(".alt2-job-4");
        std::fs::create_dir_all(&work_dir).unwrap();
        let first = work_dir.join("clip_1.mp4");
        let second = work_dir.join("clip_2.mp4");
        std::fs::write(&first, b"1").unwrap();
        std::fs::write(&second, b"2").unwrap();

        let temp_out = dir.join("multi.txt");
        let payload = format!(
            "\nNA\n{}\nNone\n{}\n   \nNA\n",
            first.display(),
            second.display()
        );
        std::fs::write(&temp_out, payload).unwrap();

        let resolved = super::resolve_output_path(&temp_out, &[], &work_dir, &dir);
        assert_eq!(resolved.as_deref(), Some(second.as_path()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn download_command_includes_no_simulate_print_to_file_and_utf8_env() {
        let yt = YtDlp::default();
        let work_dir = PathBuf::from(r"C:\tmp\work");
        let temp_file = PathBuf::from(r"C:\tmp\alt2_out_test.txt");
        let opt = super::QualityOption {
            label: "1080p".into(),
            args: vec!["-f".into(), "bv+ba/b".into()],
        };
        let cmd = yt.build_download_command(
            "https://x.com/user/status/123",
            &work_dir,
            &temp_file,
            &opt,
            false,
        );
        let std_cmd = cmd.as_std();
        let args: Vec<String> = std_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|a| a == "--no-simulate"));
        let ptf_idx = args
            .iter()
            .position(|a| a == "--print-to-file")
            .expect("--print-to-file flag present");
        assert_eq!(args.get(ptf_idx + 1).map(String::as_str), Some("after_move:%(filepath,filename)s"));
        assert_eq!(
            args.get(ptf_idx + 2).map(String::as_str),
            Some(temp_file.to_string_lossy().as_ref())
        );

        let envs: Vec<(String, Option<String>)> = std_cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();
        assert!(envs.contains(&("PYTHONUTF8".into(), Some("1".into()))));
        assert!(envs.contains(&("PYTHONIOENCODING".into(), Some("utf-8".into()))));
    }

    #[test]
    fn temp_path_guard_removes_file_on_drop() {
        let path = {
            let guard = super::TempPathGuard::new_in_temp_dir();
            std::fs::write(guard.path(), b"test").unwrap();
            assert!(guard.path().exists());
            guard.path().to_path_buf()
        };
        assert!(!path.exists());
    }

    #[test]
    fn gif_detection_identifies_twitter_tenor_giphy_and_gif_urls_without_false_positives() {
        let empty_format = |url: Option<&str>, acodec: Option<&str>| Format {
            format_id: Some("1".into()),
            ext: Some("mp4".into()),
            height: Some(480),
            width: Some(640),
            fps: Some(30.0),
            vcodec: Some("avc1".into()),
            acodec: acodec.map(str::to_string),
            tbr: None,
            abr: None,
            filesize: None,
            filesize_approx: None,
            format_note: None,
            dynamic_range: None,
            url: url.map(str::to_string),
        };
        let base_info = || MediaInfo {
            id: Some("id".into()),
            title: Some("Sample".into()),
            uploader: None,
            duration: Some(4.0),
            ext: Some("mp4".into()),
            webpage_url: None,
            original_url: None,
            url: None,
            extractor: None,
            channel: None,
            thumbnail: None,
            kind: None,
            formats: Vec::new(),
            entries: Vec::new(),
            playlist_count: None,
        };

        // 1. Twitter /tweet_video/ CDN URL -> true
        let mut tw_gif = base_info();
        tw_gif.extractor = Some("twitter".into());
        tw_gif.formats.push(empty_format(
            Some("https://video.twimg.com/tweet_video/abc123.mp4"),
            Some("none"),
        ));
        assert!(tw_gif.is_gif());

        // 2. .gif / .gifv URL -> true
        let mut gifv = base_info();
        gifv.webpage_url = Some("https://i.imgur.com/sample.gifv?foo=1".into());
        assert!(gifv.is_gif());

        // 3. Tenor & Giphy -> true
        let mut tenor = base_info();
        tenor.extractor = Some("Tenor".into());
        assert!(tenor.is_gif());

        let mut giphy = base_info();
        giphy.extractor = Some("Giphy".into());
        assert!(giphy.is_gif());

        // 4. Regular YouTube or Twitter video WITH audio -> false
        let mut yt_vid = base_info();
        yt_vid.extractor = Some("youtube".into());
        yt_vid.duration = Some(120.0);
        yt_vid.formats.push(empty_format(
            Some("https://rr1.googlevideo.com/videoplayback"),
            Some("mp4a.40.2"),
        ));
        assert!(!yt_vid.is_gif());

        let mut tw_vid = base_info();
        tw_vid.extractor = Some("twitter".into());
        tw_vid.duration = Some(12.0);
        tw_vid.formats.push(empty_format(
            Some("https://video.twimg.com/ext_tw_video/123/pu/vid/720x720/a.mp4"),
            Some("mp4a.40.2"),
        ));
        assert!(!tw_vid.is_gif());
    }

    #[test]
    fn build_gif_ffmpeg_args_includes_palette_filters_loop_progress_and_clamped_fps() {
        let input = PathBuf::from(r"C:\Downloads\clip.mp4");
        let output = PathBuf::from(r"C:\Downloads\clip.gif");

        // High FPS (60) is clamped to 24
        let args_high = super::build_gif_ffmpeg_args(&input, &output, Some(60.0));
        let vf_high = &args_high[args_high.iter().position(|a| a == "-vf").unwrap() + 1];
        assert!(vf_high.contains("fps=24,"));
        assert!(vf_high.contains("palettegen=stats_mode=diff"));
        assert!(vf_high.contains("paletteuse=dither=bayer"));
        assert!(args_high.windows(2).any(|w| w == ["-loop", "0"]));
        assert!(args_high.windows(2).any(|w| w == ["-progress", "pipe:2"]));

        // Low FPS (5) is clamped to 10
        let args_low = super::build_gif_ffmpeg_args(&input, &output, Some(5.0));
        let vf_low = &args_low[args_low.iter().position(|a| a == "-vf").unwrap() + 1];
        assert!(vf_low.contains("fps=10,"));

        // Missing FPS defaults to 15
        let args_def = super::build_gif_ffmpeg_args(&input, &output, None);
        let vf_def = &args_def[args_def.iter().position(|a| a == "-vf").unwrap() + 1];
        assert!(vf_def.contains("fps=15,"));
    }
}
