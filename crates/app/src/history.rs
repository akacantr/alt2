use crate::state::config_dir_path;
use serde::{Deserialize, Serialize};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::Foundation::SYSTEMTIME;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryStatus {
    #[default]
    Queued,
    Downloading,
    Converting,
    Completed,
    Failed,
    Cancelled,
}

impl HistoryStatus {
    pub fn to_slint_code(self) -> i32 {
        match self {
            Self::Queued => 0,
            Self::Downloading => 1,
            Self::Converting => 2,
            Self::Completed => 3,
            Self::Failed => 4,
            Self::Cancelled => 5,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Downloading | Self::Converting)
    }
}

/// Filters history records (newest-first) by combining the active status tab
/// (`0=All, 1=Active, 2=Completed, 3=Failed`) and a case-insensitive search
/// query across `title`, `uploader`, `url`, `quality_label`, and `error_summary`.
pub fn filter_history<'a>(
    records: &'a [HistoryRecord],
    status_filter: i32,
    query: &str,
) -> Vec<&'a HistoryRecord> {
    let needle = query.trim().to_ascii_lowercase();
    records
        .iter()
        .rev()
        .filter(|rec| match status_filter {
            1 => rec.status.is_active(),
            2 => rec.status == HistoryStatus::Completed,
            3 => matches!(rec.status, HistoryStatus::Failed | HistoryStatus::Cancelled),
            _ => true,
        })
        .filter(|rec| {
            if needle.is_empty() {
                return true;
            }
            rec.title.to_ascii_lowercase().contains(&needle)
                || rec.uploader.to_ascii_lowercase().contains(&needle)
                || rec.url.to_ascii_lowercase().contains(&needle)
                || rec.quality_label.to_ascii_lowercase().contains(&needle)
                || rec.error_summary.to_ascii_lowercase().contains(&needle)
        })
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryRecord {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub uploader: String,
    pub quality_label: String,
    pub option_args: Vec<String>,
    pub is_direct_file: bool,
    pub is_gif: bool,
    pub source_fps: Option<f64>,
    pub duration_secs: Option<f64>,
    pub thumbnail_path: Option<String>,
    pub output_path: Option<String>,
    pub status: HistoryStatus,
    pub error_summary: String,
    pub error_detail: String,
    pub created_at: String,
}

impl Default for HistoryRecord {
    fn default() -> Self {
        Self {
            id: 0,
            url: String::new(),
            title: String::new(),
            uploader: String::new(),
            quality_label: String::new(),
            option_args: Vec::new(),
            is_direct_file: false,
            is_gif: false,
            source_fps: None,
            duration_secs: None,
            thumbnail_path: None,
            output_path: None,
            status: HistoryStatus::Queued,
            error_summary: String::new(),
            error_detail: String::new(),
            created_at: String::new(),
        }
    }
}

pub fn current_local_timestamp() -> String {
    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute
    )
}

pub fn history_file_path() -> PathBuf {
    config_dir_path().join("history.json")
}

pub fn thumbnails_dir_path() -> PathBuf {
    config_dir_path().join("thumbnails")
}

/// Loads download history from `%APPDATA%\alt2\history.json` and marks any
/// interrupted in-progress jobs from a previous session as `Failed`.
pub fn load_history() -> Vec<HistoryRecord> {
    load_history_from(&history_file_path())
}

pub fn load_history_from(path: &Path) -> Vec<HistoryRecord> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut records = serde_json::from_str::<Vec<HistoryRecord>>(&raw).unwrap_or_default();
    let mut recovered = false;
    for rec in &mut records {
        if rec.status.is_active() {
            rec.status = HistoryStatus::Failed;
            rec.error_summary = "Interrupted before completion".to_string();
            rec.error_detail =
                "The application exited before this download could finish.".to_string();
            recovered = true;
        }
    }
    if recovered {
        save_history_to(path, &records);
    }
    records
}

/// Atomically persists history records to `%APPDATA%\alt2\history.json`.
pub fn save_history(records: &[HistoryRecord]) {
    save_history_to(&history_file_path(), records);
}

pub fn save_history_to(path: &Path, records: &[HistoryRecord]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(json) = serde_json::to_string_pretty(records) else {
        return;
    };
    let tmp_path = path.with_extension("json.tmp");
    if fs::write(&tmp_path, &json).is_err() {
        return;
    }

    let src_wide: Vec<u16> = tmp_path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let dst_wide: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let moved = unsafe {
        MoveFileExW(
            src_wide.as_ptr(),
            dst_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        ) != 0
    };
    if !moved {
        let _ = fs::rename(&tmp_path, path);
    }
}

/// Persists a decoded thumbnail pixel buffer to `%APPDATA%\alt2\thumbnails\<job_id>.jpg`.
pub fn save_thumbnail_cache(
    job_id: u64,
    buffer: &SharedPixelBuffer<Rgba8Pixel>,
) -> Option<String> {
    let dir = thumbnails_dir_path();
    fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{job_id}.jpg"));
    let rgba = image::RgbaImage::from_raw(
        buffer.width(),
        buffer.height(),
        buffer.as_bytes().to_vec(),
    )?;
    let rgb = image::DynamicImage::ImageRgba8(rgba).to_rgb8();
    rgb.save(&path).ok()?;
    Some(path.to_string_lossy().into_owned())
}

/// Loads a cached thumbnail `.jpg` from disk into a `slint::Image`.
pub fn load_thumbnail_image(path: &str) -> Option<Image> {
    let img = image::open(path).ok()?.to_rgba8();
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        img.as_raw(),
        img.width(),
        img.height(),
    );
    Some(Image::from_rgba8(buf))
}

/// Removes cached thumbnails that are no longer referenced by any remaining record.
pub fn cleanup_unused_thumbnails(remaining: &[HistoryRecord]) {
    let dir = thumbnails_dir_path();
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let keep: HashSet<PathBuf> = remaining
        .iter()
        .filter_map(|r| r.thumbnail_path.as_deref().map(PathBuf::from))
        .collect();

    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_file() && !keep.contains(&path) {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_history_path(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "alt2-history-{label}-{}-{nanos}.json",
            std::process::id()
        ))
    }

    #[test]
    fn saves_loads_and_recovers_interrupted_jobs() {
        let path = temp_history_path("recover");
        let records = vec![
            HistoryRecord {
                id: 1,
                url: "https://example.com/a".into(),
                title: "Done Video".into(),
                uploader: "Creator".into(),
                quality_label: "1080p".into(),
                status: HistoryStatus::Completed,
                output_path: Some(r"C:\Downloads\a.mp4".into()),
                created_at: "2026-12-21 20:00".into(),
                ..HistoryRecord::default()
            },
            HistoryRecord {
                id: 2,
                url: "https://example.com/b".into(),
                title: "Interrupted Video".into(),
                status: HistoryStatus::Downloading,
                ..HistoryRecord::default()
            },
            HistoryRecord {
                id: 3,
                url: "https://example.com/c".into(),
                title: "Queued Video".into(),
                status: HistoryStatus::Queued,
                ..HistoryRecord::default()
            },
        ];

        save_history_to(&path, &records);
        let loaded = load_history_from(&path);
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded[0].status, HistoryStatus::Completed);
        assert_eq!(loaded[1].status, HistoryStatus::Failed);
        assert_eq!(loaded[1].error_summary, "Interrupted before completion");
        assert_eq!(loaded[2].status, HistoryStatus::Failed);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn filter_history_combines_status_tab_and_case_insensitive_search() {
        let records = vec![
            HistoryRecord {
                id: 1,
                url: "https://youtube.com/watch?v=111".into(),
                title: "Rust Async Deep Dive".into(),
                uploader: "Jon Gjengset".into(),
                quality_label: "1080p".into(),
                status: HistoryStatus::Completed,
                ..HistoryRecord::default()
            },
            HistoryRecord {
                id: 2,
                url: "https://x.com/user/status/222".into(),
                title: "Synthwave Mix".into(),
                uploader: "RetroFM".into(),
                quality_label: "Only sound (mp3)".into(),
                status: HistoryStatus::Failed,
                error_summary: "Network timeout / connection failed".into(),
                ..HistoryRecord::default()
            },
            HistoryRecord {
                id: 3,
                url: "https://youtube.com/watch?v=333".into(),
                title: "Rust Slint Tutorial".into(),
                uploader: "Slint Team".into(),
                quality_label: "720p".into(),
                status: HistoryStatus::Downloading,
                ..HistoryRecord::default()
            },
        ];

        // Search across title (case-insensitive)
        let rust_all = filter_history(&records, 0, "RUST");
        assert_eq!(rust_all.len(), 2);

        // Combine Active tab + search
        let rust_active = filter_history(&records, 1, "rust");
        assert_eq!(rust_active.len(), 1);
        assert_eq!(rust_active[0].id, 3);

        // Search by error summary + Failed tab
        let net_failed = filter_history(&records, 3, "timeout");
        assert_eq!(net_failed.len(), 1);
        assert_eq!(net_failed[0].id, 2);

        // Search by format/quality label
        let mp3 = filter_history(&records, 0, "mp3");
        assert_eq!(mp3.len(), 1);
        assert_eq!(mp3[0].id, 2);

        // Search by URL
        let x_link = filter_history(&records, 0, "x.com");
        assert_eq!(x_link.len(), 1);
        assert_eq!(x_link[0].id, 2);
    }
}
