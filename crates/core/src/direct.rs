use crate::ytdlp::Progress;
use reqwest::header::CONTENT_DISPOSITION;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::io::AsyncWriteExt;
use url::Url;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_TARGET_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, thiserror::Error)]
pub enum DirectDownloadError {
    #[error("HTTP request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("File operation failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("The server returned an empty or invalid file name")]
    InvalidFilename,
}

pub fn suggested_filename(url: &str) -> String {
    Url::parse(url)
        .ok()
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
    mut on_progress: impl FnMut(Progress),
) -> Result<PathBuf, DirectDownloadError> {
    tokio::fs::create_dir_all(out_dir).await?;
    let response = reqwest::Client::new()
        .get(url)
        .send()
        .await?
        .error_for_status()?;

    let filename = response
        .headers()
        .get(CONTENT_DISPOSITION)
        .and_then(|value| value.to_str().ok())
        .and_then(filename_from_disposition)
        .map(|name| sanitize_filename(&name))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| suggested_filename(url));
    if filename.is_empty() {
        return Err(DirectDownloadError::InvalidFilename);
    }

    let total = response.content_length();
    let target = unique_path(out_dir, &filename);
    let temp_path = target.with_file_name(format!(
        ".{}.{}.{}.part",
        target.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .await?;
    let mut cleanup = TempFile(temp_path.clone());
    let mut response = response;
    let mut downloaded = 0_u64;
    let started = Instant::now();

    while let Some(chunk) = response.chunk().await? {
        file.write_all(&chunk).await?;
        downloaded = downloaded.saturating_add(chunk.len() as u64);
        let percent = total
            .filter(|size| *size > 0)
            .map(|size| downloaded as f32 * 100.0 / size as f32)
            .unwrap_or(0.0);
        let elapsed = started.elapsed().as_secs_f64().max(0.001);
        let bytes_per_second = downloaded as f64 / elapsed;
        let speed = format_bytes(bytes_per_second);
        let eta = total
            .filter(|size| bytes_per_second > 0.0 && *size > downloaded)
            .map(|size| format_duration(((size - downloaded) as f64 / bytes_per_second) as u64))
            .unwrap_or_default();
        on_progress(Progress {
            percent,
            speed: format!("{speed}/s"),
            eta,
        });
    }

    file.flush().await?;
    drop(file);
    tokio::fs::rename(&temp_path, &target).await?;
    cleanup.0.clear();
    Ok(target)
}

fn filename_from_disposition(value: &str) -> Option<String> {
    value.split(';').skip(1).find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("filename")
            .then(|| value.trim().trim_matches('"').to_string())
    })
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
    cleaned.trim_matches([' ', '.']).chars().take(180).collect()
}

fn unique_path(directory: &Path, filename: &str) -> PathBuf {
    let candidate = directory.join(filename);
    let sequence = NEXT_TARGET_ID.fetch_add(1, Ordering::Relaxed);
    if sequence == 1 && !candidate.exists() {
        return candidate;
    }
    let path = Path::new(filename);
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let extension = path.extension().map(|ext| ext.to_string_lossy());
    for index in sequence.max(1).. {
        let name = match &extension {
            Some(ext) => format!("{stem} ({index}).{ext}"),
            None => format!("{stem} ({index})"),
        };
        let candidate = directory.join(name);
        if !candidate.exists() {
            return candidate;
        }
    }
    unreachable!()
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

struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{filename_from_disposition, sanitize_filename, suggested_filename};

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
    }

    #[test]
    fn reads_content_disposition_filename() {
        assert_eq!(
            filename_from_disposition("attachment; filename=\"report.pdf\""),
            Some("report.pdf".into())
        );
    }
}
