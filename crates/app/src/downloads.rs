use super::*;

pub(super) struct DownloadEntry {
    pub(super) id: u64,
    pub(super) title: String,
    pub(super) quality: String,
    pub(super) format: String,
    pub(super) progress: f32,
    pub(super) speed: String,
    pub(super) eta: String,
    pub(super) state: DownloadState,
    pub(super) hide_from_normal_view: bool,
    pub(super) file_path: Option<PathBuf>,
    pub(super) abort_handle: Option<tokio::task::AbortHandle>,
    pub(super) thumbnail: Option<Image>,
}

pub(super) enum DownloadState {
    Queued,
    Downloading,
    Completed,
    Cancelled,
    Failed(String),
}

pub(super) fn on_download_started(ui: &BarWindow, id: u64) {
    with_state(|s| {
        if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) {
            if matches!(&download.state, DownloadState::Queued) {
                download.state = DownloadState::Downloading;
            }
        }
    });
    refresh_downloads(ui);
}

pub(super) fn on_progress(ui: &BarWindow, id: u64, p: &Progress) {
    with_state(|s| {
        if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) {
            if matches!(&download.state, DownloadState::Downloading) {
                download.progress = (p.percent / 100.0).clamp(0.0, 1.0);
                download.speed.clone_from(&p.speed);
                download.eta.clone_from(&p.eta);
            }
        }
    });
    refresh_downloads(ui);
}

pub(super) fn on_download_done(ui: &BarWindow, id: u64, result: Result<PathBuf, String>) {
    with_state(|s| {
        if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) {
            download.abort_handle = None;
            if !matches!(&download.state, DownloadState::Cancelled) {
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
    });
    refresh_downloads(ui);
    schedule_compact_expiry_refresh(ui, id);
}

pub(super) fn refresh_downloads(ui: &BarWindow) -> bool {
    let history_mode = ui.get_history_mode();
    let english = ui.get_ui_language() == 1;
    let (labels, details, thumbnails, progress, active, completed, cancelled, visible_ids) =
        with_state(|s| {
            let rows: Vec<_> = s
                .downloads
                .iter()
                .filter(|download| is_download_visible(download, history_mode))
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
                    };
                    (
                        download.id,
                        SharedString::from(label),
                        SharedString::from(if english {
                            format!(
                                "Quality: {} · Format: {}",
                                localize_quality_label(&download.quality, 1),
                                if download.format == "Otomatik" {
                                    "Automatic"
                                } else {
                                    download.format.as_str()
                                }
                            )
                        } else {
                            format!("Kalite: {} · Format: {}", download.quality, download.format)
                        }),
                        download.thumbnail.clone().unwrap_or_default(),
                        download.progress,
                        matches!(
                            &download.state,
                            DownloadState::Queued | DownloadState::Downloading
                        ),
                        matches!(&download.state, DownloadState::Completed),
                        matches!(&download.state, DownloadState::Cancelled),
                    )
                })
                .collect();
            let visible_ids: Vec<u64> = rows.iter().map(|row| row.0).collect();
            let (labels, details, thumbnails, progress, active, completed, cancelled) =
                rows.into_iter().fold(
                    (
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
                    ),
                     row| {
                        labels.push(row.1);
                        details.push(row.2);
                        thumbnails.push(row.3);
                        progress.push(row.4);
                        active.push(row.5);
                        completed.push(row.6);
                        cancelled.push(row.7);
                        (
                            labels, details, thumbnails, progress, active, completed, cancelled,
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
    visible_ids.is_empty()
}

pub(super) fn has_active_downloads(downloads: &[DownloadEntry]) -> bool {
    downloads.iter().any(|download| {
        matches!(
            &download.state,
            DownloadState::Queued | DownloadState::Downloading
        )
    })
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
                        DownloadState::Queued | DownloadState::Downloading
                    ),
                    download.file_path.clone(),
                )
            })
    });
    let Some((id, completed, active, path)) = row else {
        return;
    };
    if completed {
        if let Some(path) = path {
            open_download_path(path);
        }
    } else if active && ui.get_compact() {
        expand_bar(ui);
    } else if active {
        cancel_download(ui, id);
    }
}

pub(super) fn cancel_download(ui: &BarWindow, id: u64) {
    let abort_handle = with_state(|s| {
        s.downloads
            .iter()
            .find(|download| download.id == id)
            .and_then(|download| download.abort_handle.clone())
    });
    if let Some(abort_handle) = abort_handle {
        abort_handle.abort();
    }
    with_state(|s| {
        if let Some(download) = s.downloads.iter_mut().find(|download| download.id == id) {
            download.abort_handle = None;
            download.state = DownloadState::Cancelled;
            download.hide_from_normal_view = false;
        }
    });
    refresh_downloads(ui);
    schedule_compact_expiry_refresh(ui, id);
}
