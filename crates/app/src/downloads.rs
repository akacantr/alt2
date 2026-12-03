use super::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tokio::sync::watch;

pub(super) struct DownloadEntry {
    pub(super) id: u64,
    pub(super) title: String,
    pub(super) quality: String,
    pub(super) format: String,
    pub(super) progress: f32,
    pub(super) progress_detail: String,
    pub(super) speed: String,
    pub(super) eta: String,
    pub(super) state: DownloadState,
    pub(super) hide_from_normal_view: bool,
    pub(super) file_path: Option<PathBuf>,
    pub(super) abort_handle: Option<tokio::task::AbortHandle>,
    pub(super) thumbnail: Option<Image>,
    pub(super) source_url: String,
    pub(super) option_args: Vec<String>,
    pub(super) output_dir: PathBuf,
    pub(super) direct_file: bool,
    pub(super) is_playlist: bool,
    pub(super) playlist_count: usize,
    pub(super) control: DownloadControl,
    pub(super) control_rx: watch::Receiver<DownloadCommand>,
    pub(super) completed_playlist_index: usize,
    pub(super) current_playlist_index: Option<usize>,
    pub(super) format_progress: HashMap<String, f32>,
    pub(super) last_history_persist: Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", content = "error")]
pub(super) enum DownloadState {
    Queued,
    Downloading,
    Paused,
    Retrying,
    Completed,
    Cancelled,
    Failed(String),
    Interrupted,
}

fn calculate_playlist_progress(
    completed_index: &mut usize,
    current_index: &mut Option<usize>,
    format_progress: &mut HashMap<String, f32>,
    progress: &Progress,
    playlist_count: usize,
) -> Option<(f32, String)> {
    if playlist_count == 0 {
        return None;
    }
    if progress.video_completed {
        let index = progress.playlist_index.or(*current_index)?;
        *completed_index = (*completed_index).max(index);
        *current_index = None;
        format_progress.clear();
        return Some((
            *completed_index as f32 / playlist_count as f32,
            format!(
                "Playlist: {}/{} videos completed",
                completed_index, playlist_count
            ),
        ));
    }
    let index = progress.playlist_index?;
    if *current_index != Some(index) {
        *current_index = Some(index);
        format_progress.clear();
    }
    let key = progress
        .format_id
        .clone()
        .unwrap_or_else(|| "__default".into());
    let value = format_progress.entry(key).or_insert(0.0);
    *value = value.max(progress.percent.clamp(0.0, 100.0));
    let video_percent =
        (format_progress.values().sum::<f32>() / format_progress.len().max(1) as f32).min(99.5);
    let completed_before = (*completed_index).max(index.saturating_sub(1));
    let overall = (completed_before as f32 + video_percent / 100.0) / playlist_count as f32;
    Some((
        overall.clamp(0.0, 1.0),
        format!("Playlist: {index}/{playlist_count} · Current video: {video_percent:.0}%"),
    ))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PersistedDownload {
    id: u64,
    title: String,
    quality: String,
    format: String,
    progress: f32,
    state: DownloadState,
    file_path: Option<PathBuf>,
    source_url: String,
    option_args: Vec<String>,
    output_dir: PathBuf,
    direct_file: bool,
    is_playlist: bool,
    playlist_count: usize,
    #[serde(default)]
    completed_playlist_index: usize,
}

pub(super) fn load_download_history() -> (Vec<DownloadEntry>, u64) {
    let Some(path) = download_history_path() else {
        return (Vec::new(), 1);
    };
    restore_downloads(read_persisted_records(&path))
}

fn read_persisted_records(path: &Path) -> Vec<PersistedDownload> {
    let parse = |candidate: &Path| {
        let bytes = fs::read(candidate).ok()?;
        if let Ok(records) = serde_json::from_slice::<Vec<PersistedDownload>>(&bytes) {
            return Some(records);
        }
        // A syntactically valid history may still contain one malformed record
        // from an interrupted/older writer. Keep every independently valid job.
        let value = serde_json::from_slice::<serde_json::Value>(&bytes).ok()?;
        let records = value
            .as_array()?
            .iter()
            .filter_map(|record| serde_json::from_value::<PersistedDownload>(record.clone()).ok())
            .collect::<Vec<_>>();
        Some(records)
    };
    if let Some(records) = parse(path) {
        return records;
    }
    if path.exists() {
        quarantine_history_file(path);
    }
    let backup = path.with_extension("json.bak");
    if let Some(records) = parse(&backup) {
        return records;
    }
    if backup.exists() {
        quarantine_history_file(&backup);
        crate::diagnostic_log!("İndirme geçmişi ve yedeği okunamadı; yeni geçmiş oluşturulacak.");
    }
    Vec::new()
}

fn quarantine_history_file(path: &Path) {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("downloads.json");
    let quarantine = path.with_file_name(format!("{name}.corrupt-{timestamp}"));
    if let Err(error) = fs::rename(path, &quarantine) {
        crate::diagnostic_log!("Bozuk indirme geçmişi karantinaya alınamadı: {error}");
    }
}

fn restore_downloads(records: Vec<PersistedDownload>) -> (Vec<DownloadEntry>, u64) {
    let mut next_id = 1;
    let downloads = records
        .into_iter()
        .filter_map(|record| {
            if record.id == 0 || record.source_url.trim().is_empty() {
                return None;
            }
            next_id = next_id.max(record.id.saturating_add(1));
            let state = match record.state {
                DownloadState::Queued
                | DownloadState::Downloading
                | DownloadState::Retrying
                | DownloadState::Interrupted => DownloadState::Paused,
                other => other,
            };
            let (control, control_rx) = DownloadControl::new();
            Some(DownloadEntry {
                id: record.id,
                title: record.title,
                quality: record.quality,
                format: record.format,
                progress: record.progress.clamp(0.0, 1.0),
                progress_detail: String::new(),
                speed: String::new(),
                eta: String::new(),
                state,
                hide_from_normal_view: false,
                file_path: record.file_path,
                abort_handle: None,
                thumbnail: None,
                source_url: record.source_url,
                option_args: record.option_args,
                output_dir: record.output_dir,
                direct_file: record.direct_file,
                is_playlist: record.is_playlist,
                playlist_count: record.playlist_count,
                control,
                control_rx,
                completed_playlist_index: record.completed_playlist_index,
                current_playlist_index: None,
                format_progress: HashMap::new(),
                last_history_persist: Instant::now(),
            })
        })
        .collect();
    (downloads, next_id)
}

pub(super) fn persist_download_history(downloads: &[DownloadEntry]) {
    let Some(path) = download_history_path() else {
        return;
    };
    let records = persisted_downloads(downloads);
    let Some(parent) = path.parent() else { return };
    if let Err(error) = fs::create_dir_all(parent) {
        crate::diagnostic_log!("İndirme geçmişi klasörü oluşturulamadı: {error}");
        return;
    }
    let bytes = match serde_json::to_vec_pretty(&records) {
        Ok(bytes) => bytes,
        Err(error) => {
            crate::diagnostic_log!("İndirme geçmişi kodlanamadı: {error}");
            return;
        }
    };
    let temp = path.with_extension("json.tmp");
    if let Err(error) = fs::write(&temp, bytes) {
        crate::diagnostic_log!("İndirme geçmişi geçici dosyaya yazılamadı: {error}");
        return;
    }
    backup_history_if_valid(&path);
    if let Err(error) = replace_history_file(&temp, &path) {
        let _ = fs::remove_file(&temp);
        crate::diagnostic_log!("İndirme geçmişi kaydedilemedi; mevcut kayıt korundu: {error}");
    }
}

fn persisted_downloads(downloads: &[DownloadEntry]) -> Vec<PersistedDownload> {
    downloads
        .iter()
        .map(|download| PersistedDownload {
            id: download.id,
            title: download.title.clone(),
            quality: download.quality.clone(),
            format: download.format.clone(),
            progress: download.progress,
            state: match &download.state {
                DownloadState::Downloading => DownloadState::Paused,
                state => state.clone(),
            },
            file_path: download.file_path.clone(),
            source_url: download.source_url.clone(),
            option_args: download.option_args.clone(),
            output_dir: download.output_dir.clone(),
            direct_file: download.direct_file,
            is_playlist: download.is_playlist,
            playlist_count: download.playlist_count,
            completed_playlist_index: download.completed_playlist_index,
        })
        .collect()
}

fn backup_history_if_valid(path: &Path) {
    let Ok(bytes) = fs::read(path) else {
        return;
    };
    let valid = serde_json::from_slice::<Vec<PersistedDownload>>(&bytes).is_ok()
        || serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .is_some_and(|value| value.is_array());
    if valid {
        let backup = path.with_extension("json.bak");
        let temp = path.with_extension("json.bak.tmp");
        if let Err(error) = fs::copy(path, &temp) {
            crate::diagnostic_log!("İndirme geçmişi geçici yedeğe kopyalanamadı: {error}");
            return;
        }
        if let Err(error) = replace_history_file(&temp, &backup) {
            let _ = fs::remove_file(&temp);
            crate::diagnostic_log!("İndirme geçmişi yedeği atomik güncellenemedi: {error}");
        }
    }
}

#[cfg(windows)]
fn replace_history_file(temp: &Path, destination: &Path) -> std::io::Result<()> {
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
    // SAFETY: both paths are valid, NUL-terminated UTF-16 buffers that remain
    // alive for the duration of the synchronous Win32 call.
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
fn replace_history_file(temp: &Path, destination: &Path) -> std::io::Result<()> {
    fs::rename(temp, destination)
}

fn download_history_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|path| path.join("alt2").join("downloads.json"))
}

pub(super) fn on_download_started(ui: &BarWindow, id: u64) {
    with_state(|s| {
        if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) {
            if matches!(
                &download.state,
                DownloadState::Queued | DownloadState::Retrying
            ) {
                download.state = DownloadState::Downloading;
            }
        }
    });
    with_state(|s| persist_download_history(&s.downloads));
    refresh_downloads(ui);
}

pub(super) fn on_progress(ui: &BarWindow, id: u64, p: &Progress, playlist_count: usize) {
    with_state(|s| {
        let mut should_persist = false;
        if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) {
            if matches!(&download.state, DownloadState::Downloading) {
                let mut playlist_detail = None;
                if playlist_count > 0 && (p.video_completed || p.playlist_index.is_some()) {
                    if let Some((overall, detail)) = calculate_playlist_progress(
                        &mut download.completed_playlist_index,
                        &mut download.current_playlist_index,
                        &mut download.format_progress,
                        p,
                        playlist_count,
                    ) {
                        download.progress = overall;
                        playlist_detail = Some(if ui.get_ui_language() == 1 {
                            detail
                        } else {
                            detail
                                .replace("Playlist:", "Çalma listesi:")
                                .replace("videos completed", "video tamamlandı")
                                .replace("Current video:", "Mevcut video:")
                        });
                    }
                } else {
                    download.progress = download.progress.max((p.percent / 100.0).clamp(0.0, 1.0));
                }
                download.speed.clone_from(&p.speed);
                download.eta.clone_from(&p.eta);
                if !p.speed.is_empty() {
                    let speed_eta = if p.eta.is_empty() {
                        p.speed.clone()
                    } else {
                        format!("{} · ETA {}", p.speed, p.eta)
                    };
                    download.progress_detail = playlist_detail
                        .map(|detail| format!("{detail} · {speed_eta}"))
                        .unwrap_or(speed_eta);
                } else if let Some(detail) = playlist_detail {
                    download.progress_detail = detail;
                }
                should_persist = p.video_completed
                    || download.last_history_persist.elapsed() >= Duration::from_secs(1);
                if should_persist {
                    download.last_history_persist = Instant::now();
                }
            }
        }
        if should_persist {
            persist_download_history(&s.downloads);
        }
    });
    refresh_downloads(ui);
}

pub(super) fn on_playlist_progress(
    ui: &BarWindow,
    id: u64,
    progress: f32,
    completed: usize,
    total: usize,
    active: usize,
    english: bool,
) {
    with_state(|s| {
        let mut persist = false;
        if let Some(download) = s.downloads.iter_mut().find(|download| download.id == id) {
            if matches!(download.state, DownloadState::Downloading) {
                // Playlist progress is an aggregate of completed children and
                // currently active children. If a child fails and is removed
                // from the active set, allow the aggregate to reflect that
                // loss rather than retaining a misleading stale maximum.
                download.progress = progress.clamp(0.0, 1.0);
                download.speed.clear();
                download.eta.clear();
                download.progress_detail = if english {
                    format!("Playlist: {completed}/{total} videos completed · {active} active")
                } else {
                    format!("Çalma listesi: {completed}/{total} video tamamlandı · {active} etkin")
                };
                persist = download.last_history_persist.elapsed() >= Duration::from_secs(1);
                if persist {
                    download.last_history_persist = Instant::now();
                }
            }
        }
        if persist {
            persist_download_history(&s.downloads);
        }
    });
    refresh_downloads(ui);
}

pub(super) fn on_download_done(ui: &BarWindow, id: u64, result: Result<PathBuf, String>) {
    let sound = with_state(|s| {
        let mut sound = None;
        let sound_success = s.settings.sound_success;
        let sound_failure = s.settings.sound_failure;
        if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) {
            download.abort_handle = None;
            if !matches!(&download.state, DownloadState::Cancelled) {
                sound = completion_sound(result.is_ok(), sound_success, sound_failure);
                match result {
                    Ok(path) => {
                        download.progress = 1.0;
                        download.file_path = Some(path);
                        download.state = DownloadState::Completed;
                    }
                    Err(message) => download.state = DownloadState::Failed(message),
                }
                download.hide_from_normal_view = false;
            }
        }
        sound
    });
    if let Some(kind) = sound {
        // Windows' built-in notification sounds avoid bundled audio assets and
        // remain opt-in through the two independent settings switches.
        unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::MessageBeep(kind);
        }
    }
    with_state(|s| persist_download_history(&s.downloads));
    refresh_downloads(ui);
    schedule_compact_expiry_refresh(ui, id);
}

fn completion_sound(success: bool, sound_success: bool, sound_failure: bool) -> Option<u32> {
    match (success, sound_success, sound_failure) {
        (true, true, _) => Some(0x0000_0000),
        (false, _, true) => Some(0x0000_0010),
        _ => None,
    }
}

pub(super) fn refresh_downloads(ui: &BarWindow) -> bool {
    let history_mode = ui.get_history_mode();
    let english = ui.get_ui_language() == 1;
    let history_query = ui.get_history_query().to_string().to_lowercase();
    let history_status = ui.get_history_status_index();
    let (
        labels,
        details,
        thumbnails,
        progress,
        active,
        completed,
        cancelled,
        paused,
        retryable,
        visible_ids,
    ) = with_state(|s| {
        let rows: Vec<_> = s
            .downloads
            .iter()
            .filter(|download| is_download_visible(download, history_mode))
            .filter(|download| {
                !history_mode
                    || download_matches_history_filter(download, &history_query, history_status)
            })
            .map(|download| {
                let label = match &download.state {
                    DownloadState::Queued => format!(
                        "{} · {}",
                        if english { "Queued" } else { "Sırada" },
                        download.title
                    ),
                    DownloadState::Downloading => {
                        format!("{:.0}% · {}", download.progress * 100.0, download.title)
                    }
                    DownloadState::Paused => format!(
                        "{} · {}",
                        if english { "Paused" } else { "Duraklatıldı" },
                        download.title
                    ),
                    DownloadState::Retrying => format!(
                        "{} · {}",
                        if english {
                            "Retrying"
                        } else {
                            "Yeniden deneniyor"
                        },
                        download.title
                    ),
                    DownloadState::Completed => format!("✓ {}", download.title),
                    DownloadState::Cancelled => format!(
                        "{} · {}",
                        if english {
                            "Cancelled"
                        } else {
                            "İptal edildi"
                        },
                        download.title
                    ),
                    DownloadState::Failed(message) => {
                        format!("✕ {} · {}", download.title, message)
                    }
                    DownloadState::Interrupted => format!(
                        "{} · {}",
                        if english { "Interrupted" } else { "Kesildi" },
                        download.title
                    ),
                };
                (
                    download.id,
                    SharedString::from(label),
                    SharedString::from(if english {
                        let base = format!(
                            "Quality: {} · Format: {}",
                            localize_quality_label(&download.quality, 1),
                            if download.format == "Otomatik" {
                                "Automatic"
                            } else {
                                download.format.as_str()
                            }
                        );
                        if download.progress_detail.is_empty() {
                            base
                        } else {
                            format!("{} · {base}", download.progress_detail)
                        }
                    } else {
                        let base =
                            format!("Kalite: {} · Format: {}", download.quality, download.format);
                        if download.progress_detail.is_empty() {
                            base
                        } else {
                            format!("{} · {base}", download.progress_detail)
                        }
                    }),
                    download.thumbnail.clone().unwrap_or_default(),
                    download.progress,
                    matches!(
                        &download.state,
                        DownloadState::Queued
                            | DownloadState::Downloading
                            | DownloadState::Retrying
                    ),
                    matches!(&download.state, DownloadState::Completed),
                    matches!(&download.state, DownloadState::Cancelled),
                    matches!(&download.state, DownloadState::Paused),
                    matches!(
                        &download.state,
                        DownloadState::Failed(_)
                            | DownloadState::Cancelled
                            | DownloadState::Interrupted
                    ) && download.abort_handle.is_none(),
                )
            })
            .collect();
        let visible_ids: Vec<u64> = rows.iter().map(|row| row.0).collect();
        let (
            labels,
            details,
            thumbnails,
            progress,
            active,
            completed,
            cancelled,
            paused,
            retryable,
        ) = rows.into_iter().fold(
            (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            ),
            |(
                mut labels,
                mut details,
                mut thumbnails,
                mut progress,
                mut active,
                mut completed,
                mut cancelled,
                mut paused,
                mut retryable,
            ),
             row| {
                labels.push(row.1);
                details.push(row.2);
                thumbnails.push(row.3);
                progress.push(row.4);
                active.push(row.5);
                completed.push(row.6);
                cancelled.push(row.7);
                paused.push(row.8);
                retryable.push(row.9);
                (
                    labels, details, thumbnails, progress, active, completed, cancelled, paused,
                    retryable,
                )
            },
        );
        s.visible_download_ids = visible_ids.clone();
        (
            labels,
            details,
            thumbnails,
            progress,
            active,
            completed,
            cancelled,
            paused,
            retryable,
            visible_ids,
        )
    });
    ui.set_download_labels(ModelRc::new(VecModel::from(labels)));
    ui.set_download_details(ModelRc::new(VecModel::from(details)));
    ui.set_download_thumbnails(ModelRc::new(VecModel::from(thumbnails)));
    ui.set_download_progresses(ModelRc::new(VecModel::from(progress)));
    ui.set_download_active(ModelRc::new(VecModel::from(active)));
    ui.set_download_completed(ModelRc::new(VecModel::from(completed)));
    ui.set_download_cancelled(ModelRc::new(VecModel::from(cancelled)));
    ui.set_download_paused(ModelRc::new(VecModel::from(paused)));
    ui.set_download_retryable(ModelRc::new(VecModel::from(retryable)));
    visible_ids.is_empty()
}

fn download_matches_history_filter(download: &DownloadEntry, query: &str, status: i32) -> bool {
    if !query.is_empty()
        && !download.title.to_lowercase().contains(query)
        && !download.source_url.to_lowercase().contains(query)
        && !match &download.state {
            DownloadState::Failed(message) => message.to_lowercase().contains(query),
            _ => false,
        }
    {
        return false;
    }
    match status {
        1 => matches!(
            download.state,
            DownloadState::Queued
                | DownloadState::Downloading
                | DownloadState::Retrying
                | DownloadState::Paused
        ),
        2 => matches!(download.state, DownloadState::Completed),
        3 => matches!(
            download.state,
            DownloadState::Failed(_) | DownloadState::Cancelled | DownloadState::Interrupted
        ),
        _ => true,
    }
}

pub(super) fn has_active_downloads(downloads: &[DownloadEntry]) -> bool {
    downloads.iter().any(|download| {
        matches!(
            &download.state,
            DownloadState::Queued | DownloadState::Downloading | DownloadState::Retrying
        )
    })
}

pub(super) fn pause_all_downloads() {
    with_state(|s| {
        for download in &mut s.downloads {
            if matches!(
                &download.state,
                DownloadState::Queued | DownloadState::Downloading | DownloadState::Retrying
            ) {
                download.control.command(DownloadCommand::Paused);
                download.state = DownloadState::Paused;
            }
        }
        persist_download_history(&s.downloads);
    });
}

pub(super) fn schedule_compact_expiry_refresh(ui: &BarWindow, id: u64) {
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_secs(5), move || {
        if let Some(ui) = weak.upgrade() {
            with_state(|s| {
                if let Some(download) = s.downloads.iter_mut().find(|download| download.id == id) {
                    download.hide_from_normal_view = true;
                }
            });
            if refresh_downloads(&ui) && ui.get_compact() {
                hide_bar(&ui);
            }
        }
    });
}

pub(super) fn is_download_visible(download: &DownloadEntry, history_mode: bool) -> bool {
    history_mode || !download.hide_from_normal_view
}

pub(super) fn handle_download_row_click(ui: &BarWindow, index: usize) {
    let row = with_state(|s| {
        let id = *s.visible_download_ids.get(index)?;
        s.downloads
            .iter()
            .find(|download| download.id == id)
            .map(|download| {
                (
                    download.id,
                    matches!(&download.state, DownloadState::Completed),
                    matches!(
                        &download.state,
                        DownloadState::Queued
                            | DownloadState::Downloading
                            | DownloadState::Paused
                            | DownloadState::Retrying
                    ),
                    download.file_path.clone(),
                )
            })
    });
    let Some((_id, completed, active, path)) = row else {
        return;
    };
    if completed {
        if let Some(path) = path {
            open_download_path(path);
        }
    } else if active && ui.get_compact() {
        expand_bar(ui);
    }
}

pub(super) fn copy_download_url(ui: &BarWindow, index: usize) {
    let url = with_state(|s| {
        let id = *s.visible_download_ids.get(index)?;
        s.downloads
            .iter()
            .find(|download| download.id == id)
            .map(|download| download.source_url.clone())
    });
    let Some(url) = url else { return };
    match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(url)) {
        Ok(()) => ui.set_settings_status(localized(
            ui,
            "Bağlantı panoya kopyalandı.",
            "Link copied to clipboard.",
        )),
        Err(error) => ui.set_settings_status(
            format!(
                "{}: {error}",
                localized(ui, "Panoya kopyalanamadı", "Could not copy link")
            )
            .into(),
        ),
    }
}

pub(super) fn open_completed_download(ui: &BarWindow, index: usize) {
    let path = with_state(|s| {
        let id = *s.visible_download_ids.get(index)?;
        s.downloads
            .iter()
            .find(|download| {
                download.id == id && matches!(&download.state, DownloadState::Completed)
            })
            .and_then(|download| download.file_path.clone())
    });
    if let Some(path) = path {
        open_download_file(path);
    } else {
        ui.set_settings_status(localized(
            ui,
            "Tamamlanan dosya bulunamadı.",
            "Completed file could not be found.",
        ));
    }
}

pub(super) fn cancel_download(ui: &BarWindow, id: u64) {
    with_state(|s| {
        if let Some(download) = s.downloads.iter_mut().find(|download| download.id == id) {
            download.control.command(DownloadCommand::Cancelled);
            download.state = DownloadState::Cancelled;
            download.hide_from_normal_view = false;
        }
        persist_download_history(&s.downloads);
    });
    refresh_downloads(ui);
    schedule_compact_expiry_refresh(ui, id);
}

pub(super) fn pause_download(ui: &BarWindow, id: u64) {
    with_state(|s| {
        if let Some(download) = s.downloads.iter_mut().find(|download| download.id == id) {
            if matches!(
                &download.state,
                DownloadState::Queued | DownloadState::Downloading | DownloadState::Retrying
            ) {
                download.control.command(DownloadCommand::Paused);
                download.state = DownloadState::Paused;
                download.speed.clear();
                download.eta.clear();
            }
        }
        persist_download_history(&s.downloads);
    });
    refresh_downloads(ui);
}

#[cfg(test)]
mod tests {
    use super::{
        backup_history_if_valid, calculate_playlist_progress, completion_sound,
        download_matches_history_filter, read_persisted_records, restore_downloads, DownloadState,
        PersistedDownload,
    };
    use crate::Progress;
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_file() -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("alt2-history-{}-{unique}.json", std::process::id()))
    }

    fn record(state: DownloadState) -> PersistedDownload {
        PersistedDownload {
            id: 8,
            title: "resume me".into(),
            quality: "1080p".into(),
            format: "MP4".into(),
            progress: 0.4,
            state,
            file_path: None,
            source_url: "https://example.com/file".into(),
            option_args: Vec::new(),
            output_dir: PathBuf::from("downloads"),
            direct_file: true,
            is_playlist: false,
            playlist_count: 0,
            completed_playlist_index: 2,
        }
    }

    #[test]
    fn restores_in_progress_jobs_as_paused_and_preserves_history() {
        let records = vec![
            record(DownloadState::Downloading),
            record(DownloadState::Completed),
        ];
        let (downloads, next_id) = restore_downloads(records);
        assert_eq!(next_id, 9);
        assert!(matches!(downloads[0].state, DownloadState::Paused));
        assert!(matches!(downloads[1].state, DownloadState::Completed));
        assert_eq!(downloads[0].progress, 0.4);
    }

    #[test]
    fn corrupt_history_falls_back_to_backup_or_empty() {
        let path = temp_file();
        fs::write(&path, b"not json").unwrap();
        let backup = path.with_extension("json.bak");
        fs::write(
            &backup,
            serde_json::to_vec(&vec![record(DownloadState::Paused)]).unwrap(),
        )
        .unwrap();
        assert_eq!(read_persisted_records(&path).len(), 1);
        assert!(!path.exists(), "corrupt primary should be quarantined");
        let corrupt_prefix = format!("{}.corrupt-", path.file_name().unwrap().to_string_lossy());
        let quarantined = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|candidate| {
                candidate
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&corrupt_prefix))
            })
            .expect("quarantined corrupt history should be retained");
        fs::remove_file(&backup).unwrap();
        assert!(read_persisted_records(&path).is_empty());
        fs::remove_file(quarantined).unwrap();
    }

    #[test]
    fn corrupt_history_backup_is_quarantined_when_no_valid_copy_exists() {
        let path = temp_file();
        let backup = path.with_extension("json.bak");
        fs::write(&path, b"corrupt primary").unwrap();
        fs::write(&backup, b"corrupt backup").unwrap();

        assert!(read_persisted_records(&path).is_empty());

        assert!(!path.exists());
        assert!(!backup.exists());
        let prefix = path.file_name().unwrap().to_string_lossy().into_owned();
        let quarantined = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.starts_with(&prefix) && name.contains(".corrupt-")
            })
            .collect::<Vec<_>>();
        assert_eq!(quarantined.len(), 2);
        for entry in quarantined {
            fs::remove_file(entry.path()).unwrap();
        }
    }

    #[test]
    fn invalid_primary_does_not_overwrite_the_last_known_good_backup() {
        let path = temp_file();
        let backup = path.with_extension("json.bak");
        fs::write(&path, b"corrupt primary").unwrap();
        fs::write(&backup, b"known-good backup").unwrap();

        backup_history_if_valid(&path);

        assert_eq!(fs::read(&backup).unwrap(), b"known-good backup");
        fs::remove_file(path).unwrap();
        fs::remove_file(backup).unwrap();
    }

    #[test]
    fn valid_primary_refreshes_the_history_backup() {
        let path = temp_file();
        let backup = path.with_extension("json.bak");
        fs::write(
            &path,
            serde_json::to_vec(&vec![record(DownloadState::Paused)]).unwrap(),
        )
        .unwrap();
        fs::write(&backup, b"old backup").unwrap();

        backup_history_if_valid(&path);

        assert_eq!(fs::read(&backup).unwrap(), fs::read(&path).unwrap());
        fs::remove_file(path).unwrap();
        fs::remove_file(backup).unwrap();
    }

    #[test]
    fn skips_individually_malformed_history_records() {
        let path = temp_file();
        let good = serde_json::to_value(record(DownloadState::Paused)).unwrap();
        fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!([good, { "id": "not-a-number" }])).unwrap(),
        )
        .unwrap();
        let records = read_persisted_records(&path);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, 8);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn history_file_replacement_overwrites_existing_destination() {
        let destination = temp_file();
        let temp = destination.with_extension("json.tmp");
        fs::write(&destination, b"old history").unwrap();
        fs::write(&temp, b"new history").unwrap();

        super::replace_history_file(&temp, &destination).unwrap();

        assert_eq!(fs::read(&destination).unwrap(), b"new history");
        assert!(!temp.exists());
        fs::remove_file(destination).unwrap();
    }

    #[test]
    fn playlist_progress_averages_streams_and_waits_for_after_move_marker() {
        let mut completed = 0;
        let mut current = None;
        let mut formats = HashMap::new();
        let video = Progress {
            percent: 100.0,
            speed: String::new(),
            eta: String::new(),
            playlist_index: Some(1),
            playlist_count: None,
            format_id: Some("395".into()),
            video_completed: false,
        };
        let (first_stream, _) =
            calculate_playlist_progress(&mut completed, &mut current, &mut formats, &video, 2)
                .unwrap();
        assert!(first_stream < 0.5);
        let audio = Progress {
            format_id: Some("251".into()),
            percent: 0.0,
            ..video.clone()
        };
        let (both_streams, _) =
            calculate_playlist_progress(&mut completed, &mut current, &mut formats, &audio, 2)
                .unwrap();
        assert!((both_streams - 0.25).abs() < 0.001);
        let audio_done = Progress {
            percent: 100.0,
            ..audio
        };
        let (before_marker, _) =
            calculate_playlist_progress(&mut completed, &mut current, &mut formats, &audio_done, 2)
                .unwrap();
        assert!(before_marker < 0.5);
        let done = Progress {
            video_completed: true,
            playlist_index: None,
            ..video
        };
        let (after_marker, _) =
            calculate_playlist_progress(&mut completed, &mut current, &mut formats, &done, 2)
                .unwrap();
        assert_eq!(after_marker, 0.5);
        assert_eq!(completed, 1);
    }

    #[test]
    fn sparse_playlist_entries_keep_original_indices_within_aggregate_count() {
        // The probe returns [video, null, video]. yt-dlp reports the second
        // downloadable item's original index (3), not its compact ordinal (2).
        let mut completed = 0;
        let mut current = None;
        let mut formats = HashMap::new();
        let first_done = Progress {
            percent: 100.0,
            speed: String::new(),
            eta: String::new(),
            playlist_index: Some(1),
            playlist_count: Some(3),
            format_id: None,
            video_completed: true,
        };
        let (first, first_detail) =
            calculate_playlist_progress(&mut completed, &mut current, &mut formats, &first_done, 3)
                .unwrap();
        assert!((first - 1.0 / 3.0).abs() < 0.001);
        assert!(first_detail.contains("1/3"));

        let second_in_progress = Progress {
            percent: 50.0,
            playlist_index: Some(3),
            playlist_count: Some(3),
            video_completed: false,
            ..first_done.clone()
        };
        let (middle, middle_detail) = calculate_playlist_progress(
            &mut completed,
            &mut current,
            &mut formats,
            &second_in_progress,
            3,
        )
        .unwrap();
        assert!(middle < 1.0);
        assert!(middle_detail.contains("3/3"));

        let second_done = Progress {
            video_completed: true,
            ..second_in_progress
        };
        let (finished, finished_detail) = calculate_playlist_progress(
            &mut completed,
            &mut current,
            &mut formats,
            &second_done,
            3,
        )
        .unwrap();
        assert_eq!(finished, 1.0);
        assert!(finished_detail.contains("3/3"));
        assert_eq!(completed, 3);
    }

    #[test]
    fn completion_sounds_follow_success_and_failure_preferences() {
        assert_eq!(completion_sound(true, true, true), Some(0));
        assert_eq!(completion_sound(false, true, true), Some(0x10));
        assert_eq!(completion_sound(true, false, true), None);
        assert_eq!(completion_sound(false, true, false), None);
        assert_eq!(completion_sound(true, false, false), None);
        assert_eq!(completion_sound(false, false, false), None);
    }

    #[test]
    fn history_search_and_status_filters_cover_title_url_error_and_state_buckets() {
        let (mut failed, _) = restore_downloads(vec![record(DownloadState::Failed(
            "HTTP 404 unavailable".into(),
        ))]);
        let failed = failed.pop().unwrap();
        assert!(download_matches_history_filter(&failed, "resume me", 0));
        assert!(download_matches_history_filter(
            &failed,
            "example.com/file",
            0
        ));
        assert!(download_matches_history_filter(&failed, "404", 0));
        assert!(!download_matches_history_filter(&failed, "missing", 0));
        assert!(download_matches_history_filter(&failed, "", 3));
        assert!(!download_matches_history_filter(&failed, "", 2));

        let (mut completed, _) = restore_downloads(vec![record(DownloadState::Completed)]);
        assert!(download_matches_history_filter(
            &completed.pop().unwrap(),
            "",
            2
        ));

        let (mut paused, _) = restore_downloads(vec![record(DownloadState::Paused)]);
        assert!(download_matches_history_filter(
            &paused.pop().unwrap(),
            "",
            1
        ));
    }
}
