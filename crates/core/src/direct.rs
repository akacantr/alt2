use crate::control::DownloadCommand;
use crate::ytdlp::Progress;
use reqwest::header::{
    HeaderMap, CONTENT_DISPOSITION, CONTENT_RANGE, ETAG, IF_RANGE, LAST_MODIFIED, RANGE,
    RETRY_AFTER,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use url::Url;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);
static RESERVED_TARGET_PATHS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static ACTIVE_DIRECT_JOBS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[derive(Debug, thiserror::Error)]
pub enum DirectDownloadError {
    #[error("HTTP request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("File operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("The server returned an empty or invalid file name")]
    InvalidFilename,
    #[error("Only credential-free HTTP/HTTPS URLs can be inspected")]
    InvalidUrl,
    #[error("The URL returned an HTML page instead of a downloadable file")]
    NotDownloadable,
    #[error("The server returned HTTP {0}")]
    HttpStatus(u16),
    #[error("The server returned an invalid range response: {0}")]
    InvalidRange(String),
    #[error("The response ended before the complete file was received")]
    Incomplete,
    #[error("A download with this job identifier is already using its temporary files")]
    JobAlreadyActive,
    #[error("Download paused")]
    Paused,
    #[error("Download cancelled")]
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectFileInfo {
    pub filename: String,
    pub content_type: Option<String>,
    pub size: Option<u64>,
    pub supports_resume: bool,
    pub final_url: String,
}

fn normalize_direct_url(input: &str) -> Result<String, DirectDownloadError> {
    let input = input.trim();
    if input.len() > 8192 || input.chars().any(char::is_whitespace) {
        return Err(DirectDownloadError::InvalidUrl);
    }
    let candidate = if input.contains("://") {
        input.to_string()
    } else {
        format!("https://{input}")
    };
    let parsed = Url::parse(&candidate).map_err(|_| DirectDownloadError::InvalidUrl)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(DirectDownloadError::InvalidUrl);
    }
    Ok(parsed.to_string())
}

/// Inspect a direct HTTP resource without downloading its body. HEAD is
/// preferred; servers that reject HEAD are queried with a one-byte range.
pub async fn probe_direct(url: &str) -> Result<DirectFileInfo, DirectDownloadError> {
    let url = normalize_direct_url(url)?;

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(20))
        .build()?;
    let head = client.head(&url).send().await?;
    let response = if matches!(head.status().as_u16(), 403 | 405 | 501) {
        drop(head);
        client.get(&url).header(RANGE, "bytes=0-0").send().await?
    } else {
        head
    };
    let status = response.status();
    if !status.is_success() && status.as_u16() != 206 {
        return Err(DirectDownloadError::HttpStatus(status.as_u16()));
    }

    let headers = response.headers();
    let disposition_name = headers
        .get(CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .and_then(filename_from_disposition)
        .map(|name| sanitize_filename(&name))
        .filter(|name| !name.is_empty());
    let content_type = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.split(';').next().unwrap_or(value).trim().to_string())
        .filter(|value| !value.is_empty());
    if disposition_name.is_none()
        && content_type.as_deref().is_some_and(|value| {
            value.eq_ignore_ascii_case("text/html")
                || value.eq_ignore_ascii_case("application/xhtml+xml")
        })
    {
        return Err(DirectDownloadError::NotDownloadable);
    }
    let filename = disposition_name.unwrap_or_else(|| suggested_filename(response.url().as_str()));
    let size = headers
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_content_range)
        .and_then(|(_, _, total)| total)
        // reqwest reports zero for HEAD bodies even when Content-Length
        // describes the resource representation, so read the header itself.
        .or_else(|| {
            headers
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
        });
    let has_validator = strong_etag(headers).is_some() || headers.contains_key(LAST_MODIFIED);
    let supports_resume = has_validator
        && (headers
            .get(reqwest::header::ACCEPT_RANGES)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(',')
                    .any(|item| item.trim().eq_ignore_ascii_case("bytes"))
            })
            || status.as_u16() == 206);

    Ok(DirectFileInfo {
        filename,
        content_type,
        size,
        supports_resume,
        final_url: response.url().to_string(),
    })
}

impl DirectDownloadError {
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Request(error) => {
                error.is_timeout() || error.is_connect() || error.is_body() || error.is_decode()
            }
            Self::HttpStatus(status) => {
                *status == 408 || *status == 429 || (500..600).contains(status)
            }
            Self::Incomplete => true,
            Self::Io(_)
            | Self::InvalidFilename
            | Self::InvalidUrl
            | Self::NotDownloadable
            | Self::InvalidRange(_)
            | Self::Paused
            | Self::Cancelled
            | Self::JobAlreadyActive => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResumeMetadata {
    url: String,
    filename: String,
    etag: Option<String>,
    last_modified: Option<String>,
    total: Option<u64>,
}

pub fn suggested_filename(url: &str) -> String {
    normalize_direct_url(url)
        .ok()
        .and_then(|url| Url::parse(&url).ok())
        .and_then(|parsed| {
            parsed
                .path_segments()?
                .rfind(|segment| !segment.is_empty())
                .map(str::to_string)
        })
        .map(|name| sanitize_filename(&name))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "download".to_string())
}

pub async fn download_direct(
    url: &str,
    out_dir: &Path,
    on_progress: impl FnMut(Progress),
) -> Result<PathBuf, DirectDownloadError> {
    let (_control, mut receiver) = crate::control::DownloadControl::new();
    download_direct_controlled(
        url,
        out_dir,
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed),
        &mut receiver,
        on_progress,
    )
    .await
}

pub async fn download_direct_controlled(
    url: &str,
    out_dir: &Path,
    job_id: u64,
    control: &mut watch::Receiver<DownloadCommand>,
    on_progress: impl FnMut(Progress),
) -> Result<PathBuf, DirectDownloadError> {
    download_direct_controlled_limited(url, out_dir, job_id, control, None, on_progress).await
}

pub async fn download_direct_controlled_limited(
    url: &str,
    out_dir: &Path,
    job_id: u64,
    control: &mut watch::Receiver<DownloadCommand>,
    speed_limit_kib: Option<u32>,
    mut on_progress: impl FnMut(Progress),
) -> Result<PathBuf, DirectDownloadError> {
    let url = normalize_direct_url(url)?;
    tokio::fs::create_dir_all(out_dir).await?;
    let _job_reservation = DirectJobReservation::acquire(out_dir, job_id).await?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(12))
        // A whole-request timeout would abort legitimate large downloads after
        // 45 seconds. Bound inactivity between reads instead, allowing long
        // transfers to continue while still recovering from stalled sockets.
        .read_timeout(Duration::from_secs(45))
        .build()?;
    let part_path = out_dir.join(format!(".alt2-{job_id}.part"));
    let metadata_path = out_dir.join(format!(".alt2-{job_id}.json"));
    let mut metadata = tokio::fs::read(&metadata_path)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ResumeMetadata>(&bytes).ok())
        .filter(|saved| saved.url == url);
    if metadata.is_none() {
        let _ = tokio::fs::remove_file(&part_path).await;
        let _ = tokio::fs::remove_file(&metadata_path).await;
    }

    let started = Instant::now();
    let mut attempts = 0_u32;
    let mut restarted_without_range = false;
    loop {
        let current_command = *control.borrow_and_update();
        match current_command {
            DownloadCommand::Cancelled => {
                remove_resume_files(&part_path, &metadata_path).await;
                return Err(DirectDownloadError::Cancelled);
            }
            DownloadCommand::Paused => return Err(DirectDownloadError::Paused),
            DownloadCommand::Running => {}
        }

        let offset = tokio::fs::metadata(&part_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        let mut request = client.get(&url);
        if offset > 0
            && metadata
                .as_ref()
                .is_some_and(|saved| saved.etag.is_some() || saved.last_modified.is_some())
        {
            request = request.header(RANGE, format!("bytes={offset}-"));
            if let Some(value) = metadata.as_ref().and_then(resume_validator) {
                request = request.header(IF_RANGE, value);
            }
        }
        let response = tokio::select! {
            result = request.send() => match result {
                Ok(response) => response,
                Err(error) => {
                    let error = DirectDownloadError::Request(error);
                    if !error.is_retryable() || attempts >= 3 {
                        return Err(error);
                    }
                    retry_delay_or_control(attempts, None, control, &part_path, &metadata_path).await?;
                    attempts += 1;
                    continue;
                }
            },
            changed = control.changed() => {
                let command = if changed.is_err() { DownloadCommand::Cancelled } else { *control.borrow_and_update() };
                match command {
                    DownloadCommand::Running => continue,
                    DownloadCommand::Paused => return Err(DirectDownloadError::Paused),
                    DownloadCommand::Cancelled => {
                        remove_resume_files(&part_path, &metadata_path).await;
                        return Err(DirectDownloadError::Cancelled);
                    }
                }
            }
        };

        if response.status().as_u16() == 416 {
            let range_total = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_unsatisfied_range);
            let validator_matches = metadata
                .as_ref()
                .is_some_and(|saved| response_validator_matches(saved, response.headers()));
            if offset > 0
                && range_total == Some(offset)
                && validator_matches
                && metadata
                    .as_ref()
                    .and_then(|m| m.total)
                    .is_none_or(|total| total == offset)
            {
                let saved = metadata.take().ok_or_else(|| {
                    DirectDownloadError::InvalidRange("missing resume metadata".into())
                })?;
                let target = unique_path(out_dir, &saved.filename);
                tokio::fs::rename(&part_path, target.as_path()).await?;
                let _ = tokio::fs::remove_file(&metadata_path).await;
                return Ok(target.into_path());
            }
            if !restarted_without_range {
                restarted_without_range = true;
                let _ = tokio::fs::remove_file(&part_path).await;
                metadata = None;
                continue;
            }
            return Err(DirectDownloadError::InvalidRange(
                "HTTP 416 did not match the saved partial file".into(),
            ));
        }
        let status = response.status();
        if status.as_u16() == 429 || status.is_server_error() || status.as_u16() == 408 {
            let retry_after = response
                .headers()
                .get(RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
                .map(Duration::from_secs);
            let error = DirectDownloadError::HttpStatus(status.as_u16());
            if attempts >= 3 {
                return Err(error);
            }
            retry_delay_or_control(attempts, retry_after, control, &part_path, &metadata_path)
                .await?;
            attempts += 1;
            continue;
        }
        if !status.is_success() {
            return Err(DirectDownloadError::HttpStatus(status.as_u16()));
        }

        let mut expected_response_bytes = None;
        let append = if offset > 0 && status.as_u16() == 206 {
            let content_range = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range);
            let range = content_range.filter(|(start, end, total)| {
                *start == offset && total.is_some_and(|total| *end < total)
            });
            let Some((start, end, total)) = range else {
                if !restarted_without_range {
                    restarted_without_range = true;
                    remove_resume_files(&part_path, &metadata_path).await;
                    metadata = None;
                    continue;
                }
                return Err(DirectDownloadError::InvalidRange(
                    "resumed 206 response did not contain a verifiable matching Content-Range"
                        .into(),
                ));
            };
            let total = total.expect("validated Content-Range total");
            if let Some(saved) = &metadata {
                if !response_validator_matches(saved, response.headers()) {
                    if !restarted_without_range {
                        restarted_without_range = true;
                        remove_resume_files(&part_path, &metadata_path).await;
                        metadata = None;
                        continue;
                    }
                    return Err(DirectDownloadError::InvalidRange(
                        "resource validator changed during resume".into(),
                    ));
                }
                if saved.total.is_some_and(|saved_total| saved_total != total) {
                    if !restarted_without_range {
                        restarted_without_range = true;
                        remove_resume_files(&part_path, &metadata_path).await;
                        metadata = None;
                        continue;
                    }
                    return Err(DirectDownloadError::InvalidRange(
                        "representation length changed during resume".into(),
                    ));
                }
            }
            if let Some(saved) = metadata.as_mut() {
                saved.total = Some(total);
            }
            expected_response_bytes = Some(end - start + 1);
            true
        } else if status.as_u16() == 206 {
            let content_range = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    DirectDownloadError::InvalidRange("206 response omitted Content-Range".into())
                })?;
            let (start, end, total) = parse_content_range(content_range)
                .ok_or_else(|| DirectDownloadError::InvalidRange(content_range.into()))?;
            if start != 0 {
                return Err(DirectDownloadError::InvalidRange(format!(
                    "initial response started at byte {start}"
                )));
            }
            let total = total.ok_or_else(|| {
                DirectDownloadError::InvalidRange(
                    "206 response omitted the complete representation length".into(),
                )
            })?;
            if end >= total {
                return Err(DirectDownloadError::InvalidRange(format!(
                    "Content-Range end {end} is outside representation length {total}"
                )));
            }
            expected_response_bytes = Some(end + 1);
            false
        } else {
            if offset > 0 && status.as_u16() == 200 {
                restarted_without_range = true;
            }
            false
        };

        if expected_response_bytes.is_some_and(|expected| {
            response
                .content_length()
                .is_some_and(|actual| actual != expected)
        }) {
            if append && !restarted_without_range {
                restarted_without_range = true;
                remove_resume_files(&part_path, &metadata_path).await;
                metadata = None;
                continue;
            }
            return Err(DirectDownloadError::InvalidRange(
                "206 Content-Length does not match Content-Range".into(),
            ));
        }

        let filename = response
            .headers()
            .get(CONTENT_DISPOSITION)
            .and_then(|value| value.to_str().ok())
            .and_then(filename_from_disposition)
            .map(|name| sanitize_filename(&name))
            .filter(|name| !name.is_empty())
            .or_else(|| metadata.as_ref().map(|saved| saved.filename.clone()))
            .unwrap_or_else(|| suggested_filename(&url));
        if filename.is_empty() {
            return Err(DirectDownloadError::InvalidFilename);
        }
        let response_total = if status.as_u16() == 206 {
            response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range)
                .and_then(|(_, _, total)| total)
        } else {
            response.content_length()
        };
        let previous = if append { metadata.as_ref() } else { None };
        let total = response_total.or_else(|| previous.and_then(|m| m.total));
        let saved = ResumeMetadata {
            url: url.clone(),
            filename: filename.clone(),
            etag: strong_etag(response.headers())
                .map(str::to_string)
                .or_else(|| previous.and_then(|m| m.etag.clone())),
            last_modified: response
                .headers()
                .get(LAST_MODIFIED)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
                .or_else(|| previous.and_then(|m| m.last_modified.clone())),
            total,
        };
        write_metadata(&metadata_path, &saved).await?;
        metadata = Some(saved);

        let mut file_options = tokio::fs::OpenOptions::new();
        file_options.write(true).create(true);
        if append {
            file_options.append(true);
        } else {
            file_options.truncate(true);
        }
        let file = file_options.open(&part_path).await?;
        let mut file = Some(file);
        let mut downloaded = if append { offset } else { 0 };
        let mut response_received = 0_u64;
        let mut response = response;
        loop {
            tokio::select! {
                chunk = response.chunk() => match chunk {
                    Ok(Some(chunk)) => {
                        file.as_mut().expect("download file is open").write_all(&chunk).await?;
                        if let Some(limit_kib) = speed_limit_kib.filter(|limit| *limit > 0) {
                            let target = Duration::from_secs_f64(
                                chunk.len() as f64 / (limit_kib as f64 * 1024.0),
                            );
                            tokio::time::sleep(target).await;
                        }
                        downloaded = downloaded.saturating_add(chunk.len() as u64);
                        response_received = response_received.saturating_add(chunk.len() as u64);
                        let percent = total.filter(|size| *size > 0).map(|size| downloaded as f32 * 100.0 / size as f32).unwrap_or(0.0);
                        let elapsed = started.elapsed().as_secs_f64().max(0.001);
                        let speed = format_bytes(downloaded as f64 / elapsed);
                        let eta = total.filter(|size| downloaded < *size).map(|size| format_duration(((size - downloaded) as f64 / (downloaded as f64 / elapsed).max(1.0)) as u64)).unwrap_or_default();
                        on_progress(Progress { percent: percent.clamp(0.0, 100.0), speed: format!("{speed}/s"), eta, playlist_index: None, playlist_count: None, format_id: None, video_completed: false, postprocessing: false, postprocess_time_secs: None });
                    }
                    Ok(None) => break,
                    Err(error) => {
                        file.as_mut().expect("download file is open").flush().await?;
                        drop(file.take());
                        let error = DirectDownloadError::Request(error);
                        if !error.is_retryable() || attempts >= 3 { return Err(error); }
                        retry_delay_or_control(attempts, None, control, &part_path, &metadata_path).await?;
                        attempts += 1;
                        break;
                    }
                },
                changed = control.changed() => {
                    let command = if changed.is_err() { DownloadCommand::Cancelled } else { *control.borrow_and_update() };
                    match command {
                        DownloadCommand::Running => continue,
                        DownloadCommand::Paused => {
                            let open_file = file.as_mut().expect("download file is open");
                            open_file.flush().await?;
                            open_file.sync_all().await?;
                            drop(file.take());
                            return Err(DirectDownloadError::Paused);
                        }
                        DownloadCommand::Cancelled => {
                            if let Some(open_file) = file.as_mut() { open_file.flush().await?; }
                            drop(file.take());
                            remove_resume_files(&part_path, &metadata_path).await;
                            return Err(DirectDownloadError::Cancelled);
                        }
                    }
                }
            }
        }
        drop(file);
        if expected_response_bytes.is_some_and(|expected| response_received != expected) {
            if append && !restarted_without_range {
                restarted_without_range = true;
                remove_resume_files(&part_path, &metadata_path).await;
                metadata = None;
                continue;
            }
            return Err(DirectDownloadError::InvalidRange(format!(
                "206 body contained {response_received} bytes; expected {}",
                expected_response_bytes.unwrap_or_default()
            )));
        }
        if !part_path.exists() {
            continue;
        }
        let actual = tokio::fs::metadata(&part_path).await?.len();
        if total.is_some_and(|expected| actual < expected) {
            if attempts >= 3 {
                return Err(DirectDownloadError::Incomplete);
            }
            retry_delay_or_control(attempts, None, control, &part_path, &metadata_path).await?;
            attempts += 1;
            continue;
        }
        let target = unique_path(out_dir, &filename);
        tokio::fs::rename(&part_path, target.as_path()).await?;
        let _ = tokio::fs::remove_file(&metadata_path).await;
        return Ok(target.into_path());
    }
}

struct DirectJobReservation {
    key: String,
}

impl DirectJobReservation {
    async fn acquire(directory: &Path, job_id: u64) -> Result<Self, DirectDownloadError> {
        let directory = tokio::fs::canonicalize(directory).await?;
        let key = format!("{}#{job_id}", target_path_key(&directory));
        let mut active = ACTIVE_DIRECT_JOBS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !active.insert(key.clone()) {
            return Err(DirectDownloadError::JobAlreadyActive);
        }
        Ok(Self { key })
    }
}

impl Drop for DirectJobReservation {
    fn drop(&mut self) {
        ACTIVE_DIRECT_JOBS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key);
    }
}

/// Remove resumable data when a paused/failed job is explicitly cancelled.
/// Completed output files are never touched.
pub async fn cleanup_direct_download(out_dir: &Path, job_id: u64) {
    let part_path = out_dir.join(format!(".alt2-{job_id}.part"));
    let metadata_path = out_dir.join(format!(".alt2-{job_id}.json"));
    let temp_metadata_path = out_dir.join(format!(".alt2-{job_id}.json.tmp"));
    remove_resume_files(&part_path, &metadata_path).await;
    let _ = tokio::fs::remove_file(temp_metadata_path).await;
}

async fn retry_delay(attempt: u32, retry_after: Option<Duration>) {
    tokio::time::sleep(retry_delay_duration(attempt, retry_after)).await;
}

fn retry_delay_duration(attempt: u32, retry_after: Option<Duration>) -> Duration {
    retry_after
        .map(|delay| delay.min(Duration::from_secs(60)))
        .unwrap_or_else(|| Duration::from_millis(300 * (1_u64 << attempt.min(4))))
}

async fn retry_delay_or_control(
    attempt: u32,
    retry_after: Option<Duration>,
    control: &mut watch::Receiver<DownloadCommand>,
    part_path: &Path,
    metadata_path: &Path,
) -> Result<(), DirectDownloadError> {
    tokio::select! {
        _ = retry_delay(attempt, retry_after) => Ok(()),
        changed = control.changed() => {
            let command = if changed.is_err() {
                DownloadCommand::Cancelled
            } else {
                *control.borrow_and_update()
            };
            match command {
                DownloadCommand::Running => Ok(()),
                DownloadCommand::Paused => Err(DirectDownloadError::Paused),
                DownloadCommand::Cancelled => {
                    remove_resume_files(part_path, metadata_path).await;
                    Err(DirectDownloadError::Cancelled)
                }
            }
        }
    }
}

async fn write_metadata(path: &Path, metadata: &ResumeMetadata) -> Result<(), DirectDownloadError> {
    let bytes =
        serde_json::to_vec(metadata).map_err(|error| std::io::Error::other(error.to_string()))?;
    let temp = path.with_extension("json.tmp");
    tokio::fs::write(&temp, bytes).await?;
    if let Err(error) = replace_metadata_file(&temp, path).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(DirectDownloadError::Io(std::io::Error::new(
            error.kind(),
            format!("resume metadata replacement failed; previous metadata was preserved: {error}"),
        )));
    }
    Ok(())
}

#[cfg(windows)]
async fn replace_metadata_file(temp: &Path, destination: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let temp: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: both paths are NUL-terminated UTF-16 buffers that remain alive
    // for the duration of this synchronous Win32 call.
    let succeeded = unsafe {
        MoveFileExW(
            temp.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if succeeded == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
async fn replace_metadata_file(temp: &Path, destination: &Path) -> std::io::Result<()> {
    tokio::fs::rename(temp, destination).await
}

async fn remove_resume_files(part: &Path, metadata: &Path) {
    let _ = tokio::fs::remove_file(part).await;
    let _ = tokio::fs::remove_file(metadata).await;
}

fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let value = value.strip_prefix("bytes ")?;
    let (range, total) = value.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let start = start.parse().ok()?;
    let end = end.parse().ok()?;
    if end < start {
        return None;
    }
    let total = if total == "*" {
        None
    } else {
        Some(total.parse().ok()?)
    };
    if total.is_some_and(|total| total <= end) {
        return None;
    }
    Some((start, end, total))
}

fn response_validator_matches(saved: &ResumeMetadata, headers: &HeaderMap) -> bool {
    if let Some(etag) = saved.etag.as_deref().filter(|etag| !etag.starts_with("W/")) {
        strong_etag(headers).is_some_and(|value| value == etag)
    } else if let Some(last_modified) = saved.last_modified.as_deref() {
        headers
            .get(LAST_MODIFIED)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value == last_modified)
    } else {
        false
    }
}

fn strong_etag(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(ETAG)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.trim_start().starts_with("W/"))
}

fn resume_validator(metadata: &ResumeMetadata) -> Option<&str> {
    metadata
        .etag
        .as_deref()
        .filter(|etag| !etag.starts_with("W/"))
        .or(metadata.last_modified.as_deref())
}

fn parse_unsatisfied_range(value: &str) -> Option<u64> {
    value.strip_prefix("bytes */")?.parse().ok()
}

fn filename_from_disposition(value: &str) -> Option<String> {
    let parts: Vec<_> = value.split(';').skip(1).collect();
    if let Some(encoded) = parts.iter().find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("filename*")
            .then(|| disposition_parameter_value(value))
            .flatten()
    }) {
        let encoded = encoded
            .split_once("''")
            .map(|(_, value)| value)
            .unwrap_or(&encoded);
        return Some(percent_decode_filename(encoded));
    }
    parts.into_iter().find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("filename")
            .then(|| disposition_parameter_value(value))
            .flatten()
    })
}

fn disposition_parameter_value(value: &str) -> Option<String> {
    let value = value.trim();
    if let Some(quoted) = value.strip_prefix('"') {
        return Some(quoted.strip_suffix('"')?.to_string());
    }
    if value.contains('"') {
        return None;
    }
    Some(value.to_string())
}

fn percent_decode_filename(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                decoded.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex_value(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

fn sanitize_filename(name: &str) -> String {
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = leaf
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let cleaned: String = cleaned.trim_matches([' ', '.']).chars().take(180).collect();
    if cleaned.is_empty() {
        return cleaned;
    }
    let stem = cleaned
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches([' ', '.']);
    let upper = stem.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            upper.strip_prefix(prefix).is_some_and(|suffix| {
                suffix.len() == 1 && suffix.as_bytes()[0].is_ascii_digit() && suffix != "0"
            })
        });
    if reserved {
        format!("_{cleaned}")
    } else {
        cleaned
    }
}

struct TargetPathReservation {
    path: PathBuf,
    key: String,
}

impl TargetPathReservation {
    fn as_path(&self) -> &Path {
        &self.path
    }

    fn into_path(self) -> PathBuf {
        self.path.clone()
    }
}

impl Drop for TargetPathReservation {
    fn drop(&mut self) {
        RESERVED_TARGET_PATHS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key);
    }
}

fn unique_path(directory: &Path, filename: &str) -> TargetPathReservation {
    let mut reserved = RESERVED_TARGET_PATHS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let candidate = directory.join(filename);
    if !candidate.exists() {
        let key = target_path_key(&candidate);
        if reserved.insert(key.clone()) {
            return TargetPathReservation {
                path: candidate,
                key,
            };
        }
    }
    let path = Path::new(filename);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path.extension().map(|ext| ext.to_string_lossy());
    for index in 1_u64.. {
        let name = match &extension {
            Some(ext) => format!("{stem} ({index}).{ext}"),
            None => format!("{stem} ({index})"),
        };
        let candidate = directory.join(name);
        if !candidate.exists() {
            let key = target_path_key(&candidate);
            if reserved.insert(key.clone()) {
                return TargetPathReservation {
                    path: candidate,
                    key,
                };
            }
        }
    }
    unreachable!()
}

fn target_path_key(path: &Path) -> String {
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

fn format_bytes(bytes_per_second: f64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes_per_second;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

fn format_duration(seconds: u64) -> String {
    if seconds >= 3600 {
        format!(
            "{:02}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        cleanup_direct_download, download_direct_controlled, filename_from_disposition,
        parse_content_range, probe_direct, retry_delay_duration, retry_delay_or_control,
        sanitize_filename, suggested_filename, unique_path, write_metadata, DirectDownloadError,
        DirectJobReservation, ResumeMetadata,
    };
    use crate::control::{DownloadCommand, DownloadControl};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    static TEMP_DIRECTORY_COUNTER: AtomicU64 = AtomicU64::new(0);

    async fn test_server() -> (String, TcpListener) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        (format!("http://{address}/asset.bin"), listener)
    }

    async fn read_request(listener: &TcpListener) -> (tokio::net::TcpStream, String) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = vec![0; 8192];
        let read = stream.read(&mut bytes).await.unwrap();
        (stream, String::from_utf8_lossy(&bytes[..read]).to_string())
    }

    #[tokio::test]
    async fn direct_probe_reads_filename_type_size_and_range_support_from_head() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut stream, request) = read_request(&listener).await;
            assert!(request.starts_with("HEAD /asset.bin HTTP/1.1"));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Disposition: attachment; filename=\"report.pdf\"\r\nContent-Type: application/pdf\r\nContent-Length: 4096\r\nAccept-Ranges: bytes\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });

        let info = probe_direct(&url).await.unwrap();
        assert_eq!(info.filename, "report.pdf");
        assert_eq!(info.content_type.as_deref(), Some("application/pdf"));
        assert_eq!(info.size, Some(4096));
        assert!(info.supports_resume);
        assert_eq!(info.final_url, url);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn direct_probe_falls_back_to_a_one_byte_range_when_head_is_unsupported() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut head, request) = read_request(&listener).await;
            assert!(request.starts_with("HEAD /asset.bin HTTP/1.1"));
            head.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            drop(head);

            let (mut get, request) = read_request(&listener).await;
            assert!(request.starts_with("GET /asset.bin HTTP/1.1"));
            assert!(request.to_ascii_lowercase().contains("range: bytes=0-0"));
            get.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/1234\r\nContent-Length: 1\r\nContent-Type: video/mp4\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nx")
                .await
                .unwrap();
        });

        let info = probe_direct(&url).await.unwrap();
        assert_eq!(info.size, Some(1234));
        assert_eq!(info.content_type.as_deref(), Some("video/mp4"));
        assert!(info.supports_resume);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn direct_probe_falls_back_when_head_is_forbidden_but_get_is_allowed() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut head, request) = read_request(&listener).await;
            assert!(request.starts_with("HEAD /asset.bin HTTP/1.1"));
            head.write_all(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
            drop(head);

            let (mut get, request) = read_request(&listener).await;
            assert!(request.starts_with("GET /asset.bin HTTP/1.1"));
            assert!(request.to_ascii_lowercase().contains("range: bytes=0-0"));
            get.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/1234\r\nContent-Length: 1\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\nx")
                .await
                .unwrap();
        });

        let info = probe_direct(&url).await.unwrap();
        assert_eq!(info.size, Some(1234));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn direct_probe_rejects_html_error_pages_even_if_the_server_advertises_ranges() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut stream, request) = read_request(&listener).await;
            assert!(request.starts_with("HEAD /asset.bin HTTP/1.1"));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: 42\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });

        assert!(matches!(
            probe_direct(&url).await,
            Err(DirectDownloadError::NotDownloadable)
        ));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn direct_probe_requires_a_validator_before_claiming_safe_resume() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = read_request(&listener).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: 4096\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });

        let info = probe_direct(&url).await.unwrap();
        assert_eq!(info.size, Some(4096));
        assert!(!info.supports_resume);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn direct_probe_does_not_treat_a_weak_etag_as_a_safe_resume_validator() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = read_request(&listener).await;
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: 4096\r\nAccept-Ranges: bytes\r\nETag: W/\"weak\"\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });

        let info = probe_direct(&url).await.unwrap();
        assert!(!info.supports_resume);
        server.await.unwrap();
    }

    fn temp_directory() -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let counter = TEMP_DIRECTORY_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "alt2-direct-{}-{unique}-{counter}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        path
    }

    fn full_response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response
    }

    #[test]
    fn derives_filename_from_url_path() {
        assert_eq!(
            suggested_filename("https://example.com/files/archive.zip?x=1"),
            "archive.zip"
        );
        assert_eq!(
            suggested_filename("https://example.com/download"),
            "download"
        );
    }

    #[test]
    fn sanitizes_path_and_windows_reserved_characters() {
        assert_eq!(sanitize_filename("../../bad:name?.zip"), "bad_name_.zip");
        assert_eq!(sanitize_filename("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_filename("nul"), "_nul");
        assert_eq!(sanitize_filename("LPT9.log"), "_LPT9.log");
        assert_eq!(sanitize_filename("normal.txt"), "normal.txt");
    }

    #[test]
    fn target_reservations_keep_original_names_and_separate_concurrent_collisions() {
        let directory = temp_directory();
        let first = unique_path(&directory, "first.mp4");
        let second = unique_path(&directory, "second.mp4");
        let duplicate = unique_path(&directory, "first.mp4");

        assert_eq!(first.as_path(), directory.join("first.mp4"));
        assert_eq!(second.as_path(), directory.join("second.mp4"));
        assert_eq!(duplicate.as_path(), directory.join("first (1).mp4"));

        drop(first);
        drop(second);
        drop(duplicate);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn rejects_concurrent_downloads_that_share_a_job_temp_file_namespace() {
        let directory = temp_directory();
        let first = DirectJobReservation::acquire(&directory, 9876)
            .await
            .unwrap();
        let second = DirectJobReservation::acquire(&directory, 9876).await;
        assert!(matches!(second, Err(DirectDownloadError::JobAlreadyActive)));
        drop(first);
        assert!(DirectJobReservation::acquire(&directory, 9876)
            .await
            .is_ok());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn resume_metadata_can_be_replaced_without_losing_the_previous_file() {
        let directory = temp_directory();
        let path = directory.join(".alt2-1.json");
        let first = ResumeMetadata {
            url: "https://example.test/file".into(),
            filename: "file.bin".into(),
            etag: Some("\"v1\"".into()),
            last_modified: None,
            total: Some(10),
        };
        let second = ResumeMetadata {
            etag: Some("\"v2\"".into()),
            total: Some(20),
            ..first.clone()
        };

        write_metadata(&path, &first).await.unwrap();
        write_metadata(&path, &second).await.unwrap();

        let saved: ResumeMetadata = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.etag.as_deref(), Some("\"v2\""));
        assert_eq!(saved.total, Some(20));
        assert!(!path.with_extension("json.tmp").exists());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn reads_content_disposition_filename() {
        assert_eq!(
            filename_from_disposition("attachment; filename=\"report.pdf\""),
            Some("report.pdf".into())
        );
        assert_eq!(
            filename_from_disposition("attachment; filename*=UTF-8''video%20clip.mp4"),
            Some("video clip.mp4".into())
        );
        assert_eq!(
            filename_from_disposition("attachment; filename=\"unterminated"),
            None
        );
    }

    #[test]
    fn parses_content_range_strictly() {
        assert_eq!(parse_content_range("bytes 5-9/10"), Some((5, 9, Some(10))));
        assert_eq!(parse_content_range("bytes 5-4/10"), None);
        assert_eq!(parse_content_range("bytes 0-9/5"), None);
        assert_eq!(parse_content_range("items 5-9/10"), None);
    }

    #[test]
    fn caps_server_retry_after_and_exponential_backoff() {
        assert_eq!(
            retry_delay_duration(0, Some(Duration::from_secs(3600))),
            Duration::from_secs(60)
        );
        assert_eq!(retry_delay_duration(4, None), Duration::from_millis(4800));
        assert_eq!(
            retry_delay_duration(99, Some(Duration::from_secs(5))),
            Duration::from_secs(5)
        );
    }

    #[tokio::test]
    async fn restarts_from_zero_when_resume_validator_changes() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut stream, request) = read_request(&listener).await;
            assert!(request.to_ascii_lowercase().contains("range: bytes=5-"));
            assert!(request.to_ascii_lowercase().contains("if-range: \"v1\""));
            stream
                .write_all(&full_response(
                    "206 Partial Content",
                    "Content-Range: bytes 5-9/10\r\nETag: \"v2\"\r\nLast-Modified: Wed, 21 Oct 2015 07:28:00 GMT\r\n",
                    b"fghij",
                ))
                .await
                .unwrap();
            drop(stream);

            let (mut restarted, request) = read_request(&listener).await;
            assert!(!request.to_ascii_lowercase().contains("range:"));
            restarted
                .write_all(&full_response("200 OK", "ETag: \"v2\"\r\n", b"new-file!"))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        std::fs::write(directory.join(".alt2-111.part"), b"abcde").unwrap();
        std::fs::write(
            directory.join(".alt2-111.json"),
            serde_json::to_vec(&ResumeMetadata {
                url: url.clone(),
                filename: "asset.bin".into(),
                etag: Some("\"v1\"".into()),
                last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".into()),
                total: Some(10),
            })
            .unwrap(),
        )
        .unwrap();
        let (_control, mut receiver) = DownloadControl::new();
        let result = download_direct_controlled(&url, &directory, 111, &mut receiver, |_| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(result).unwrap(), b"new-file!");
        assert!(!directory.join(".alt2-111.part").exists());
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn rejects_206_when_body_length_disagrees_with_content_range() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = read_request(&listener).await;
            stream
                .write_all(&full_response(
                    "206 Partial Content",
                    "Content-Range: bytes 0-9/10\r\n",
                    b"123456789",
                ))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        let (_control, mut receiver) = DownloadControl::new();
        let result = download_direct_controlled(&url, &directory, 112, &mut receiver, |_| {}).await;
        assert!(matches!(result, Err(DirectDownloadError::InvalidRange(_))));
        assert!(!directory.join("asset.bin").exists());
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn pause_interrupts_retry_backoff_without_removing_partial_data() {
        let directory = temp_directory();
        let part = directory.join(".alt2-108.part");
        let metadata = directory.join(".alt2-108.json");
        std::fs::write(&part, b"partial").unwrap();
        std::fs::write(&metadata, b"{}").unwrap();
        let (control, mut receiver) = DownloadControl::new();
        let pause = control.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            pause.command(DownloadCommand::Paused);
        });
        let started = tokio::time::Instant::now();
        let result = retry_delay_or_control(3, None, &mut receiver, &part, &metadata).await;
        assert!(matches!(result, Err(DirectDownloadError::Paused)));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(part.exists());
        assert!(metadata.exists());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn cancellation_interrupts_a_stalled_http_response() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (_stream, _) = read_request(&listener).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        });
        let directory = temp_directory();
        let (control, mut receiver) = DownloadControl::new();
        let cancel = control.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            cancel.command(DownloadCommand::Cancelled);
        });
        let started = tokio::time::Instant::now();
        let result = download_direct_controlled(&url, &directory, 109, &mut receiver, |_| {}).await;
        assert!(matches!(result, Err(DirectDownloadError::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(!directory.join(".alt2-109.part").exists());
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn resumes_after_interrupted_response_using_validated_range() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut first, _) = read_request(&listener).await;
            first.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nabcde").await.unwrap();
            first.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(40)).await;
            first.shutdown().await.unwrap();
            let (mut second, request) = read_request(&listener).await;
            assert!(request.to_ascii_lowercase().contains("range: bytes=5-"));
            assert!(request.to_ascii_lowercase().contains("if-range: \"v1\""));
            second
                .write_all(&full_response(
                    "206 Partial Content",
                    "Content-Range: bytes 5-9/10\r\nETag: \"v1\"\r\n",
                    b"fghij",
                ))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        let (_control, mut receiver) = DownloadControl::new();
        let result = download_direct_controlled(&url, &directory, 101, &mut receiver, |_| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(result).unwrap(), b"abcdefghij");
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn restarts_from_zero_when_content_length_overstates_an_early_eof_without_validator() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut first, _) = read_request(&listener).await;
            first
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabcde",
                )
                .await
                .unwrap();
            first.shutdown().await.unwrap();

            let (mut second, request) = read_request(&listener).await;
            assert!(!request.to_ascii_lowercase().contains("range:"));
            second
                .write_all(&full_response("200 OK", "", b"abcdefghij"))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        let (_control, mut receiver) = DownloadControl::new();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            download_direct_controlled(&url, &directory, 114, &mut receiver, |_| {}),
        )
        .await
        .expect("early EOF recovery must not hang")
        .unwrap();
        assert_eq!(std::fs::read(&result).unwrap(), b"abcdefghij");
        assert!(!directory.join(".alt2-114.part").exists());
        assert!(!directory.join(".alt2-114.json").exists());
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn discards_unverifiable_resume_range_and_restarts_from_zero() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut first, request) = read_request(&listener).await;
            assert!(request.to_ascii_lowercase().contains("range: bytes=5-"));
            first
                .write_all(&full_response(
                    "206 Partial Content",
                    "Content-Range: bytes 0-4/10\r\nETag: \"v1\"\r\n",
                    b"abcde",
                ))
                .await
                .unwrap();

            let (mut second, request) = read_request(&listener).await;
            assert!(!request.to_ascii_lowercase().contains("range:"));
            second
                .write_all(&full_response("200 OK", "ETag: \"v2\"\r\n", b"abcdefghij"))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        std::fs::write(directory.join(".alt2-115.part"), b"12345").unwrap();
        std::fs::write(
            directory.join(".alt2-115.json"),
            serde_json::to_vec(&ResumeMetadata {
                url: url.clone(),
                filename: "asset.bin".into(),
                etag: Some("\"v1\"".into()),
                last_modified: None,
                total: Some(10),
            })
            .unwrap(),
        )
        .unwrap();
        let (_control, mut receiver) = DownloadControl::new();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            download_direct_controlled(&url, &directory, 115, &mut receiver, |_| {}),
        )
        .await
        .expect("invalid resume recovery must not hang")
        .unwrap();
        assert_eq!(std::fs::read(result).unwrap(), b"abcdefghij");
        assert!(!directory.join(".alt2-115.part").exists());
        assert!(!directory.join(".alt2-115.json").exists());
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn filesystem_open_failure_never_publishes_or_overwrites_a_user_file() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = read_request(&listener).await;
            stream
                .write_all(&full_response("200 OK", "", b"new-content"))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        std::fs::write(directory.join("asset.bin"), b"user-owned").unwrap();
        std::fs::create_dir(directory.join(".alt2-116.part")).unwrap();
        let (_control, mut receiver) = DownloadControl::new();
        let result = download_direct_controlled(&url, &directory, 116, &mut receiver, |_| {}).await;
        assert!(matches!(result, Err(DirectDownloadError::Io(_))));
        assert_eq!(
            std::fs::read(directory.join("asset.bin")).unwrap(),
            b"user-owned"
        );
        assert!(directory.join(".alt2-116.part").is_dir());
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn restarts_safely_when_server_ignores_range() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut first, _) = read_request(&listener).await;
            first.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nabcde").await.unwrap();
            first.shutdown().await.unwrap();
            let (mut second, request) = read_request(&listener).await;
            assert!(request.to_ascii_lowercase().contains("range: bytes=5-"));
            second
                .write_all(&full_response("200 OK", "ETag: \"v1\"\r\n", b"abcdefghij"))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        let (_control, mut receiver) = DownloadControl::new();
        let result = download_direct_controlled(&url, &directory, 102, &mut receiver, |_| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(result).unwrap(), b"abcdefghij");
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn pause_preserves_partial_and_resume_appends_from_range() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut first, _) = read_request(&listener).await;
            first.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nabcd").await.unwrap();
            first.shutdown().await.unwrap();
            let (mut second, request) = read_request(&listener).await;
            assert!(request.to_ascii_lowercase().contains("range: bytes=4-"));
            second
                .write_all(&full_response(
                    "206 Partial Content",
                    "Content-Range: bytes 4-9/10\r\nETag: \"v1\"\r\n",
                    b"efghij",
                ))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        let (control, mut receiver) = DownloadControl::new();
        let pause_control = control.clone();
        let first = download_direct_controlled(&url, &directory, 103, &mut receiver, move |_| {
            pause_control.command(DownloadCommand::Paused)
        })
        .await;
        assert!(matches!(first, Err(DirectDownloadError::Paused)));
        assert_eq!(
            std::fs::metadata(directory.join(".alt2-103.part"))
                .unwrap()
                .len(),
            4
        );
        control.command(DownloadCommand::Running);
        let result = download_direct_controlled(&url, &directory, 103, &mut receiver, |_| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(result).unwrap(), b"abcdefghij");
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn permanent_http_error_is_not_retried() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = read_request(&listener).await;
            stream
                .write_all(&full_response("404 Not Found", "", b"missing"))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        let (_control, mut receiver) = DownloadControl::new();
        let result = download_direct_controlled(&url, &directory, 104, &mut receiver, |_| {}).await;
        assert!(matches!(result, Err(DirectDownloadError::HttpStatus(404))));
        server.await.unwrap();
        assert!(!directory.join(".alt2-104.part").exists());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn accepts_416_only_when_saved_representation_is_complete() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut stream, request) = read_request(&listener).await;
            assert!(request.to_ascii_lowercase().contains("range: bytes=5-"));
            stream.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */5\r\nETag: \"v1\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });
        let directory = temp_directory();
        std::fs::write(directory.join(".alt2-105.part"), b"abcde").unwrap();
        std::fs::write(
            directory.join(".alt2-105.json"),
            serde_json::to_vec(&ResumeMetadata {
                url: url.clone(),
                filename: "asset.bin".into(),
                etag: Some("\"v1\"".into()),
                last_modified: None,
                total: Some(5),
            })
            .unwrap(),
        )
        .unwrap();
        let (_control, mut receiver) = DownloadControl::new();
        let result = download_direct_controlled(&url, &directory, 105, &mut receiver, |_| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(result).unwrap(), b"abcde");
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn restarts_when_416_does_not_match_saved_partial_length() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut first, request) = read_request(&listener).await;
            assert!(request.to_ascii_lowercase().contains("range: bytes=5-"));
            first.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */7\r\nETag: \"v1\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            let (mut second, request) = read_request(&listener).await;
            assert!(!request.to_ascii_lowercase().contains("range:"));
            second
                .write_all(&full_response("200 OK", "ETag: \"v2\"\r\n", b"1234567"))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        std::fs::write(directory.join(".alt2-106.part"), b"abcde").unwrap();
        std::fs::write(
            directory.join(".alt2-106.json"),
            serde_json::to_vec(&ResumeMetadata {
                url: url.clone(),
                filename: "asset.bin".into(),
                etag: Some("\"v1\"".into()),
                last_modified: None,
                total: Some(10),
            })
            .unwrap(),
        )
        .unwrap();
        let (_control, mut receiver) = DownloadControl::new();
        let result = download_direct_controlled(&url, &directory, 106, &mut receiver, |_| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(result).unwrap(), b"1234567");
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn cancellation_removes_partial_and_resume_metadata() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = read_request(&listener).await;
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nETag: \"v1\"\r\nConnection: close\r\n\r\nabcde").await.unwrap();
            tokio::time::sleep(Duration::from_millis(150)).await;
        });
        let directory = temp_directory();
        let (control, mut receiver) = DownloadControl::new();
        let cancel_control = control.clone();
        let result = download_direct_controlled(&url, &directory, 107, &mut receiver, move |_| {
            cancel_control.command(DownloadCommand::Cancelled)
        })
        .await;
        assert!(matches!(result, Err(DirectDownloadError::Cancelled)));
        assert!(!directory.join(".alt2-107.part").exists());
        assert!(!directory.join(".alt2-107.json").exists());
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn explicit_cancel_cleanup_removes_paused_resume_data_only() {
        let directory = temp_directory();
        let part = directory.join(".alt2-110.part");
        let metadata = directory.join(".alt2-110.json");
        let temp_metadata = directory.join(".alt2-110.json.tmp");
        let completed = directory.join("already-complete.bin");
        for path in [&part, &metadata, &temp_metadata, &completed] {
            std::fs::write(path, b"data").unwrap();
        }

        cleanup_direct_download(&directory, 110).await;

        assert!(!part.exists());
        assert!(!metadata.exists());
        assert!(!temp_metadata.exists());
        assert_eq!(std::fs::read(completed).unwrap(), b"data");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn retries_temporary_server_error_but_not_permanent_client_error() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut first, _) = read_request(&listener).await;
            first
                .write_all(&full_response("503 Service Unavailable", "", b""))
                .await
                .unwrap();
            let (mut second, _) = read_request(&listener).await;
            second
                .write_all(&full_response("200 OK", "", b"recovered"))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        let (_control, mut receiver) = DownloadControl::new();
        let result = download_direct_controlled(&url, &directory, 108, &mut receiver, |_| {})
            .await
            .unwrap();
        assert_eq!(std::fs::read(result).unwrap(), b"recovered");
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[tokio::test]
    async fn existing_destination_file_is_preserved_and_download_gets_a_new_name() {
        let (url, listener) = test_server().await;
        let server = tokio::spawn(async move {
            let (mut stream, _) = read_request(&listener).await;
            stream
                .write_all(&full_response("200 OK", "", b"new-content"))
                .await
                .unwrap();
        });
        let directory = temp_directory();
        std::fs::write(directory.join("asset.bin"), b"user-file").unwrap();
        let (_control, mut receiver) = DownloadControl::new();
        let result = download_direct_controlled(&url, &directory, 113, &mut receiver, |_| {})
            .await
            .unwrap();

        assert_ne!(result, directory.join("asset.bin"));
        assert_eq!(
            std::fs::read(directory.join("asset.bin")).unwrap(),
            b"user-file"
        );
        assert_eq!(std::fs::read(result).unwrap(), b"new-content");
        server.await.unwrap();
        std::fs::remove_dir_all(directory).unwrap();
    }
}
