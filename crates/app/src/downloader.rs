use crate::errors::{parse_error, ParsedError};
use crate::queue::ActiveJob;
use crate::state::{AppConfig, DefaultQuality, FormatChoice, MediaSelection, VideoContainer};
use alt2_core::{
    classify, convert_to_gif, download_direct_controlled_limited, parse_extra_args_str,
    probe_direct, DownloadCommand, DownloadJob, DownloadOptions, LinkKind, MediaInfo,
    QualityOption, YtDlp, YtDlpError,
};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone)]
pub struct ToolStatus {
    pub name: String,
    pub installed: bool,
    pub version: String,
    pub path: String,
}

const MAX_THUMBNAIL_BYTES: usize = 5 * 1024 * 1024;
const MAX_THUMBNAIL_DIMENSION: u32 = 4096;

pub struct ProbeResult {
    pub selection: MediaSelection,
    pub thumbnail: Option<SharedPixelBuffer<Rgba8Pixel>>,
}

#[derive(Debug, Clone, Copy)]
pub struct ProgressUpdate {
    pub download_progress: f32,
    pub convert_progress: f32,
}

/// Resolves `yt-dlp`, `ffmpeg`, and `deno` executables across `%LOCALAPPDATA%\alt2\bin`,
/// WinGet Links/Packages, user directories, and `PATH`, applying structured `DownloadOptions`.
pub fn resolve_ytdlp(config: &AppConfig, is_audio_only: bool) -> YtDlp {
    let mut resolved = YtDlp::default();
    if let Some(path) = find_tool_binary("yt-dlp") {
        resolved.bin = path;
    }
    resolved.ffmpeg = find_tool_binary("ffmpeg");
    resolved.js_runtime = find_tool_binary("deno");
    resolved.output_template = Some(
        config
            .filename_template
            .resolve(&config.custom_filename_template),
    );

    let options = DownloadOptions {
        is_audio_only,
        audio_format: config.audio_format.as_str().to_string(),
        video_container: config.video_container.as_str().to_string(),
        embed_metadata: config.embed_metadata,
        embed_subtitles: config.embed_subtitles,
        cookies_from_browser: config.browser_cookies.ytdlp_browser().map(str::to_string),
        speed_limit: config.speed_limit.ytdlp_rate().map(str::to_string),
        extra_args: parse_extra_args_str(&config.advanced_args),
    };
    resolved.extra_args = options.to_ytdlp_args();
    resolved
}

pub fn find_tool_binary(name: &str) -> Option<PathBuf> {
    find_tool_binary_in(
        name,
        std::env::var_os("LOCALAPPDATA").as_deref().map(Path::new),
        std::env::var_os("USERPROFILE").as_deref().map(Path::new),
        std::env::var_os("ProgramFiles").as_deref().map(Path::new),
        std::env::var_os("PATH").as_deref(),
    )
}

fn find_tool_binary_in(
    name: &str,
    local_app_data: Option<&Path>,
    user_profile: Option<&Path>,
    program_files: Option<&Path>,
    path: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let executable = format!("{name}.exe");
    let mut search_directories = Vec::new();

    if let Some(local_app_data) = local_app_data {
        search_directories.push(local_app_data.join("alt2").join("bin"));
        search_directories.push(
            local_app_data
                .join("Microsoft")
                .join("WinGet")
                .join("Links"),
        );
    }
    if let Some(user_profile) = user_profile {
        if name == "deno" {
            search_directories.push(user_profile.join(".deno").join("bin"));
        }
    }
    if let Some(program_files) = program_files {
        search_directories.push(program_files.join("WinGet").join("Links"));
    }
    if let Some(path) = path {
        search_directories.extend(std::env::split_paths(path));
    }

    for directory in search_directories {
        let candidate = directory.join(&executable);
        if is_pe_executable(&candidate) {
            return Some(candidate);
        }
    }

    let package_prefix = match name {
        "yt-dlp" => "yt-dlp.yt-dlp_",
        "ffmpeg" => "gyan.ffmpeg.essentials_",
        "deno" => "denoland.deno_",
        _ => return None,
    };
    let mut package_directories = Vec::new();
    if let Some(local_app_data) = local_app_data {
        package_directories.push(
            local_app_data
                .join("Microsoft")
                .join("WinGet")
                .join("Packages"),
        );
    }
    if let Some(program_files) = program_files {
        package_directories.push(program_files.join("WinGet").join("Packages"));
    }
    for packages in package_directories {
        if let Ok(entries) = fs::read_dir(packages) {
            for package in entries.filter_map(Result::ok) {
                let pkg_name = package.file_name().to_string_lossy().to_ascii_lowercase();
                if pkg_name.starts_with(package_prefix) {
                    if let Some(found) = find_named_executable(&package.path(), &executable, 5) {
                        return Some(found);
                    }
                }
            }
        }
    }
    None
}

fn find_named_executable(root: &Path, executable: &str, depth: usize) -> Option<PathBuf> {
    let candidate = root.join(executable);
    if is_pe_executable(&candidate) {
        return Some(candidate);
    }
    if depth == 0 {
        return None;
    }
    for entry in fs::read_dir(root).ok()?.filter_map(Result::ok) {
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            if let Some(path) = find_named_executable(&entry.path(), executable, depth - 1) {
                return Some(path);
            }
        }
    }
    None
}

fn is_pe_executable(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0_u8; 64];
    if file.read_exact(&mut header).is_err() || &header[..2] != b"MZ" {
        return false;
    }
    let pe_offset = u32::from_le_bytes(header[0x3c..0x40].try_into().unwrap()) as u64;
    if file.seek(SeekFrom::Start(pe_offset)).is_err() {
        return false;
    }
    let mut signature = [0_u8; 4];
    file.read_exact(&mut signature).is_ok() && signature == *b"PE\0\0"
}

/// Formats seconds as `MM:SS` (or `H:MM:SS` for >= 1 hour).
pub fn format_duration(duration_secs: Option<f64>) -> Option<String> {
    let secs = duration_secs?;
    if !secs.is_finite() || secs <= 0.0 {
        return None;
    }
    let total = secs.round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        Some(format!("{hours}:{minutes:02}:{seconds:02}"))
    } else {
        Some(format!("{minutes:02}:{seconds:02}"))
    }
}

/// Formats `"Video adı (SS:DD) • Yükleyici"`.
pub fn format_media_line(title: &str, duration: Option<f64>, uploader: Option<&str>) -> String {
    let title = title.trim();
    let title_part = if title.is_empty() {
        "Untitled media".to_string()
    } else {
        title.to_string()
    };

    let with_duration = match format_duration(duration) {
        Some(dur) => format!("{title_part} ({dur})"),
        None => title_part,
    };

    match uploader.map(str::trim).filter(|u| !u.is_empty()) {
        Some(channel) => format!("{with_duration} • {channel}"),
        None => with_duration,
    }
}

/// Builds the format list for Stage 3 according to `config.default_quality`,
/// `config.audio_format`, and `config.video_container`.
pub fn build_format_choices(info: &MediaInfo, config: &AppConfig) -> Vec<FormatChoice> {
    let container_args = |selector: String| -> Vec<String> {
        let mut args = vec!["-f".into(), selector];
        if config.video_container != VideoContainer::Auto {
            let ext = config.video_container.as_str().to_string();
            args.push("--merge-output-format".into());
            args.push(ext.clone());
            args.push("--remux-video".into());
            args.push(ext);
        }
        args
    };

    let mut heights: Vec<u32> = info
        .formats
        .iter()
        .filter(|f| {
            f.vcodec
                .as_deref()
                .is_some_and(|c| !c.eq_ignore_ascii_case("none"))
        })
        .filter_map(|f| f.height)
        .filter(|&h| h >= 144)
        .collect();
    heights.sort_unstable_by(|a, b| b.cmp(a));
    heights.dedup();

    let audio_ext = config.audio_format.as_str();
    let make_audio_choice = |is_default: bool| {
        let label = if is_default {
            format!("Only sound ({audio_ext}) (default)")
        } else {
            format!("Only sound ({audio_ext})")
        };
        FormatChoice {
            label: label.clone(),
            is_default,
            is_audio_only: true,
            option: QualityOption {
                label,
                args: vec![
                    "-x".into(),
                    "--audio-format".into(),
                    audio_ext.into(),
                    "--audio-quality".into(),
                    "0".into(),
                ],
            },
        }
    };

    let mut choices = Vec::new();
    let audio_is_default = config.default_quality == DefaultQuality::AudioOnly;

    if audio_is_default {
        choices.push(make_audio_choice(true));
    }

    let gif_auto = info.is_gif() && config.auto_convert_gif;
    if heights.is_empty() {
        let is_default = !audio_is_default;
        let label = if gif_auto && is_default {
            "GIF (auto-convert) (default)".to_string()
        } else if gif_auto {
            "GIF (auto-convert)".to_string()
        } else if is_default {
            "Best quality (default)".to_string()
        } else {
            "Best quality".to_string()
        };
        choices.push(FormatChoice {
            label: label.clone(),
            is_default,
            is_audio_only: false,
            option: QualityOption {
                label,
                args: container_args("bv+ba/b".into()),
            },
        });
    } else {
        let default_height = if audio_is_default {
            None
        } else if let Some(target) = config.default_quality.target_height() {
            let picked = heights
                .iter()
                .copied()
                .find(|&h| h == target)
                .or_else(|| heights.iter().copied().find(|&h| h < target))
                .unwrap_or(heights[0]);
            Some(picked)
        } else {
            Some(heights[0])
        };

        let mut ordered = Vec::with_capacity(heights.len());
        if let Some(dh) = default_height {
            ordered.push(dh);
        }
        for h in heights {
            if Some(h) != default_height {
                ordered.push(h);
            }
        }

        for h in ordered {
            let is_default = Some(h) == default_height;
            let label = if gif_auto && is_default {
                format!("{h}p -> GIF (default)")
            } else if gif_auto {
                format!("{h}p -> GIF")
            } else if is_default {
                format!("{h}p (default)")
            } else {
                format!("{h}p")
            };
            let selector = format!("bv[height<={h}]+ba/b[height<={h}]");
            choices.push(FormatChoice {
                label: label.clone(),
                is_default,
                is_audio_only: false,
                option: QualityOption {
                    label,
                    args: container_args(selector),
                },
            });
        }
    }

    if !audio_is_default {
        choices.push(make_audio_choice(false));
    }

    choices
}

pub async fn probe_link(raw_url: String, config: AppConfig) -> Result<ProbeResult, ParsedError> {
    let trimmed = raw_url.trim().to_string();
    if trimmed.is_empty() {
        return Err(ParsedError {
            summary: "Please paste a valid link".into(),
            detail: "The link input field was empty.".into(),
        });
    }

    match classify(&trimmed) {
        Some(LinkKind::Media) => {
            let yt = resolve_ytdlp(&config, false);
            let info = yt.probe(&trimmed).await.map_err(format_ytdlp_error)?;

            let title = info
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| trimmed.clone());
            let uploader_str = info
                .uploader
                .as_deref()
                .or(info.channel.as_deref())
                .or(info.extractor.as_deref())
                .unwrap_or("")
                .trim()
                .to_string();
            let uploader_opt = (!uploader_str.is_empty()).then_some(uploader_str.as_str());
            let is_gif = info.is_gif();
            let source_fps = info.source_fps();
            let media_line = format_media_line(&title, info.duration, uploader_opt);
            let formats = build_format_choices(&info, &config);

            let thumbnail = match info.thumbnail.as_deref() {
                Some(thumb_url) => fetch_thumbnail(thumb_url).await.ok(),
                None => None,
            };

            Ok(ProbeResult {
                selection: MediaSelection {
                    url: trimmed,
                    title,
                    uploader: uploader_str,
                    media_line,
                    duration_secs: info.duration,
                    is_direct_file: false,
                    is_gif,
                    source_fps,
                    formats,
                    thumbnail: thumbnail.clone(),
                },
                thumbnail,
            })
        }
        Some(LinkKind::DirectFile) => {
            let info = probe_direct(&trimmed)
                .await
                .map_err(|e| parse_error(&e.to_string()))?;
            let media_line = info.filename.clone();
            let formats = vec![FormatChoice {
                label: "Download file (default)".to_string(),
                is_default: true,
                is_audio_only: false,
                option: QualityOption {
                    label: "Download file (default)".to_string(),
                    args: Vec::new(),
                },
            }];
            Ok(ProbeResult {
                selection: MediaSelection {
                    url: trimmed,
                    title: info.filename,
                    uploader: "Direct File".to_string(),
                    media_line,
                    duration_secs: None,
                    is_direct_file: true,
                    is_gif: false,
                    source_fps: None,
                    formats,
                    thumbnail: None,
                },
                thumbnail: None,
            })
        }
        Some(LinkKind::Spotify(_)) => Err(ParsedError {
            summary: "Spotify links are not supported directly".into(),
            detail: "Paste a YouTube, X, Instagram, TikTok, or direct media URL.".into(),
        }),
        Some(LinkKind::Magnet) | Some(LinkKind::TorrentFile) => Err(ParsedError {
            summary: "Torrent / magnet links are not supported".into(),
            detail: "Use an HTTP(S) media or direct file link.".into(),
        }),
        None => Err(parse_error("Invalid URL")),
    }
}

pub async fn run_download_job<F>(
    job: ActiveJob,
    config: AppConfig,
    mut control: watch::Receiver<DownloadCommand>,
    on_progress: F,
) -> Result<PathBuf, ParsedError>
where
    F: Fn(ProgressUpdate) + Send + Sync + 'static,
{
    let out_dir = config.download_dir_path();
    let on_progress = Arc::new(on_progress);

    if job.is_direct_file {
        let cb = Arc::clone(&on_progress);
        let speed_limit = config.speed_limit.kib_per_sec();
        let path = download_direct_controlled_limited(
            &job.url,
            &out_dir,
            job.id,
            &mut control,
            speed_limit,
            move |p| {
                cb(ProgressUpdate {
                    download_progress: (p.percent / 100.0).clamp(0.0, 1.0),
                    convert_progress: 0.0,
                });
            },
        )
        .await
        .map_err(|e| parse_error(&e.to_string()))?;
        on_progress(ProgressUpdate {
            download_progress: 1.0,
            convert_progress: 1.0,
        });
        return Ok(path);
    }

    let is_audio_only = job.option.args.iter().any(|a| a == "-x");
    let yt = resolve_ytdlp(&config, is_audio_only);
    let duration_secs = job.duration_secs.filter(|d| d.is_finite() && *d > 0.0);

    #[derive(Default)]
    struct Tracker {
        dl: f32,
        conv: f32,
        in_postprocess: bool,
        has_exact_ffmpeg_time: bool,
    }

    let tracker = Arc::new(Mutex::new(Tracker::default()));
    let estimator_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let est_tracker = Arc::clone(&tracker);
    let est_stop = Arc::clone(&estimator_stop);
    let est_cb = Arc::clone(&on_progress);
    let estimator_handle = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(120));
        loop {
            interval.tick().await;
            if est_stop.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            let update = {
                let mut t = est_tracker.lock().unwrap();
                if t.in_postprocess && !t.has_exact_ffmpeg_time && t.conv < 0.92 {
                    let step = (0.92 - t.conv) * 0.14;
                    t.conv = (t.conv + step.max(0.015)).min(0.92);
                    Some(ProgressUpdate {
                        download_progress: 1.0,
                        convert_progress: t.conv,
                    })
                } else {
                    None
                }
            };
            if let Some(u) = update {
                est_cb(u);
            }
        }
    });

    let cb = Arc::clone(&on_progress);
    let tr = Arc::clone(&tracker);
    let result = yt
        .download_controlled(
            &job.url,
            &out_dir,
            &job.option,
            DownloadJob {
                id: job.id,
                is_playlist: false,
            },
            &mut control,
            move |p| {
                let mut t = tr.lock().unwrap();
                if p.video_completed {
                    t.dl = 1.0;
                    t.conv = 1.0;
                    t.in_postprocess = false;
                } else if p.postprocessing {
                    t.dl = 1.0;
                    t.in_postprocess = true;
                    if let (Some(secs), Some(total)) = (p.postprocess_time_secs, duration_secs) {
                        t.has_exact_ffmpeg_time = true;
                        let ratio = (secs / total) as f32;
                        t.conv = t.conv.max(ratio.clamp(0.04, 0.99));
                    } else if t.conv < 0.08 {
                        t.conv = 0.08;
                    }
                } else {
                    let pct = (p.percent / 100.0).clamp(0.0, 1.0);
                    t.dl = t.dl.max(pct);
                }
                let update = ProgressUpdate {
                    download_progress: t.dl,
                    convert_progress: t.conv,
                };
                drop(t);
                cb(update);
            },
        )
        .await;

    estimator_stop.store(true, std::sync::atomic::Ordering::Release);
    let _ = estimator_handle.await;

    match result {
        Ok(path) => {
            let needs_gif_convert = job.is_gif
                && config.auto_convert_gif
                && !is_audio_only
                && !path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("gif"));
            if needs_gif_convert {
                on_progress(ProgressUpdate {
                    download_progress: 1.0,
                    convert_progress: 0.05,
                });
                let cb_gif = Arc::clone(&on_progress);
                let gif_path = convert_to_gif(
                    yt.ffmpeg.as_deref(),
                    &path,
                    job.source_fps,
                    duration_secs,
                    &mut control,
                    move |ratio| {
                        cb_gif(ProgressUpdate {
                            download_progress: 1.0,
                            convert_progress: ratio,
                        });
                    },
                )
                .await
                .map_err(format_ytdlp_error)?;
                on_progress(ProgressUpdate {
                    download_progress: 1.0,
                    convert_progress: 1.0,
                });
                return Ok(gif_path);
            }
            on_progress(ProgressUpdate {
                download_progress: 1.0,
                convert_progress: 1.0,
            });
            Ok(path)
        }
        Err(err) => Err(format_ytdlp_error(err)),
    }
}

fn format_ytdlp_error(err: YtDlpError) -> ParsedError {
    match err {
        YtDlpError::InvalidUrl => parse_error("Invalid URL"),
        YtDlpError::Paused => ParsedError {
            summary: "Download paused".into(),
            detail: "The download was paused.".into(),
        },
        YtDlpError::Cancelled => parse_error("Download cancelled"),
        YtDlpError::Timeout => parse_error("Network timed out while analyzing link"),
        YtDlpError::Io(e) if e.kind() == std::io::ErrorKind::NotFound => {
            parse_error("yt-dlp not found")
        }
        YtDlpError::Io(e) => parse_error(&format!("Process error: {e}")),
        YtDlpError::Failed(msg) => parse_error(&msg),
        YtDlpError::MissingOutputPath(diag) => ParsedError {
            summary: "yt-dlp finished but output file path could not be resolved".into(),
            detail: diag,
        },
        other => parse_error(&other.to_string()),
    }
}

async fn fetch_thumbnail(url: &str) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let url = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Invalid thumbnail scheme".into());
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent("alt2/0.1")
        .build()
        .map_err(|e| e.to_string())?;
    let response = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("Thumbnail HTTP {}", response.status()));
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_THUMBNAIL_BYTES as u64)
    {
        return Err("Thumbnail too large".into());
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > MAX_THUMBNAIL_BYTES {
        return Err("Thumbnail too large".into());
    }

    tokio::task::spawn_blocking(move || decode_thumbnail(bytes.to_vec()))
        .await
        .map_err(|e| e.to_string())?
}

fn decode_thumbnail(bytes: Vec<u8>) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let reader = image::ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let (width, height) = reader.into_dimensions().map_err(|e| e.to_string())?;
    if width == 0
        || height == 0
        || width > MAX_THUMBNAIL_DIMENSION
        || height > MAX_THUMBNAIL_DIMENSION
    {
        return Err("Unsupported thumbnail dimensions".into());
    }

    let thumb = image::load_from_memory(&bytes)
        .map_err(|e| e.to_string())?
        .thumbnail(160, 90)
        .to_rgba8();
    Ok(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        thumb.as_raw(),
        thumb.width(),
        thumb.height(),
    ))
}

/// Concurrently inspects `yt-dlp`, `ffmpeg`, and `deno` installations and versions
/// without blocking the UI thread.
pub async fn inspect_core_tools() -> Vec<ToolStatus> {
    let (ytdlp, ffmpeg, deno) = tokio::join!(
        inspect_single_tool("yt-dlp", "--version"),
        inspect_single_tool("ffmpeg", "-version"),
        inspect_single_tool("deno", "--version"),
    );
    vec![ytdlp, ffmpeg, deno]
}

async fn inspect_single_tool(name: &str, version_flag: &str) -> ToolStatus {
    let Some(path) = find_tool_binary(name) else {
        return ToolStatus {
            name: name.to_string(),
            installed: false,
            version: "Not installed".to_string(),
            path: "Not found".to_string(),
        };
    };

    let mut cmd = tokio::process::Command::new(&path);
    cmd.arg(version_flag)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);

    let version = match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            extract_short_version(name, &stdout)
        }
        Ok(Ok(_)) => "Unknown version".to_string(),
        Ok(Err(_)) => "Error".to_string(),
        Err(_) => "Timed out".to_string(),
    };

    ToolStatus {
        name: name.to_string(),
        installed: true,
        version,
        path: shorten_path_for_display(&path),
    }
}

fn extract_short_version(tool: &str, stdout: &str) -> String {
    let first_line = stdout.lines().next().unwrap_or("").trim();
    match tool {
        "ffmpeg" => {
            // "ffmpeg version 7.1-essentials_build-www.gyan.dev ..." -> "7.1"
            first_line
                .split_whitespace()
                .nth(2)
                .map(|v| v.split('-').next().unwrap_or(v).to_string())
                .unwrap_or_else(|| first_line.to_string())
        }
        "deno" => {
            // "deno 2.1.4 (stable, ...)" -> "2.1.4"
            first_line
                .split_whitespace()
                .nth(1)
                .map(str::to_string)
                .unwrap_or_else(|| first_line.to_string())
        }
        _ => first_line.to_string(),
    }
}

fn shorten_path_for_display(path: &Path) -> String {
    let text = path.to_string_lossy().into_owned();
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let profile_str = profile.to_string_lossy();
        if let Some(rest) = text.strip_prefix(profile_str.as_ref()) {
            return format!("~{rest}");
        }
    }
    text
}

/// Runs `yt-dlp -U` asynchronously and returns a concise user-facing update status.
pub async fn update_ytdlp() -> Result<String, String> {
    let path = find_tool_binary("yt-dlp")
        .ok_or_else(|| "yt-dlp not found on this system".to_string())?;

    let mut cmd = tokio::process::Command::new(&path);
    cmd.arg("-U")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);

    let output = tokio::time::timeout(Duration::from_secs(90), cmd.output())
        .await
        .map_err(|_| "Update timed out".to_string())?
        .map_err(|e| format!("Failed to run yt-dlp: {e}"))?;

    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    if output.status.success() {
        for line in combined.lines().rev() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = trimmed.to_ascii_lowercase();
            if lower.contains("up to date") || lower.contains("up-to-date") {
                return Ok("Already up to date".to_string());
            }
            if lower.contains("updated yt-dlp to") {
                return Ok(trimmed.to_string());
            }
        }
        Ok("yt-dlp update completed".to_string())
    } else {
        let err = combined
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("Update failed")
            .trim();
        let short = if err.len() > 76 {
            format!("{}...", &err[..73])
        } else {
            err.to_string()
        };
        Err(short)
    }
}
