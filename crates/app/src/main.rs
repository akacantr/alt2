#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod downloads;
mod engine;
mod hotkey;
mod media_options;
mod settings;
mod shell;
mod thumbnail;
mod winutil;
use downloads::*;
use engine::*;
use media_options::*;
use settings::*;
use shell::*;
use thumbnail::*;

use alt2_core::{
    classify, download_direct, quality_options, suggested_filename, LinkKind, MediaInfo, Progress,
    QualityOption, SpotifyKind, YtDlp, YtDlpError,
};
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};
use std::cell::RefCell;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::runtime::Handle;
use tokio::sync::Semaphore;
use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;

slint::include_modules!();

const WINDOW_TITLE: &str = "alt2Window";
const BAR_WIDTH: f32 = 680.0;
const BOTTOM_MARGIN: f32 = 16.0;
const FOCUS_GRACE: Duration = Duration::from_millis(600);
const FOCUS_POLL: Duration = Duration::from_millis(120);
const MAX_CONCURRENT_DOWNLOADS: usize = 3;
const MAX_THUMBNAIL_BYTES: usize = 5 * 1024 * 1024;
const MAX_THUMBNAIL_DIMENSION: u32 = 4096;
const PREFERRED_FORMATS: [&str; 3] = ["MP4", "MKV", "WEBM"];
const DEFAULT_QUALITIES: [&str; 11] = [
    "En iyi kalite",
    "144p",
    "240p",
    "360p",
    "480p",
    "720p",
    "1080p",
    "1440p (2K)",
    "2160p (4K)",
    "4320p (8K)",
    "Sadece ses",
];
const AUDIO_FORMATS: [&str; 5] = ["MP3", "M4A", "OPUS", "FLAC", "WAV"];
const AUDIO_QUALITIES: [&str; 5] = ["0", "320K", "256K", "192K", "128K"];
const SUBTITLE_OPTIONS: [&str; 3] = ["Kapalı", "Ayrı dosya", "Videoya göm"];

#[derive(Default)]
struct AppState {
    probe_generation: u64,
    url: String,
    title: String,
    options: Vec<QualityOption>,
    current_thumbnail: Option<String>,
    downloads: Vec<DownloadEntry>,
    visible_download_ids: Vec<u64>,
    next_download_id: u64,
    settings: AppSettings,
    engine_operation_in_progress: bool,
}

thread_local! {
    static STATE: RefCell<AppState> = RefCell::new(AppState::default());
    static FOCUS_TIMER: slint::Timer = slint::Timer::default();
}

fn with_state<R>(f: impl FnOnce(&mut AppState) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let handle = rt.handle().clone();
    let yt = YtDlp::default();
    let download_slots = Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS));

    let ui = BarWindow::new()?;
    let tray = DownloadTray::new()?;
    let settings = load_settings();
    let active_language = resolve_language(&settings.language);
    let active_shortcut = Arc::new(AtomicU32::new(
        shortcut_code(&settings.shortcut_key, settings.shortcut_modifiers)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?,
    ));
    with_state(|s| s.settings = settings.clone());
    ui.set_ui_language(active_language);
    ui.set_language_preference_index(language_preference_index(&settings.language));
    ui.set_download_directory(settings.download_directory.into());
    ui.set_preferred_format_index(format_index(&settings.preferred_format));
    ui.set_default_quality_index(quality_index(&settings.default_quality));
    ui.set_audio_format_index(audio_format_index(&settings.audio_format));
    ui.set_audio_quality_index(audio_quality_index(&settings.audio_quality));
    ui.set_subtitle_mode_index(subtitle_index(&settings.subtitle_mode));
    ui.set_embed_metadata_index(if settings.embed_metadata { 1 } else { 0 });
    ui.set_embed_thumbnail_index(if settings.embed_thumbnail { 1 } else { 0 });
    ui.set_advanced_args(settings.advanced_args.into());
    ui.set_shortcut_key(settings.shortcut_key.clone().into());
    ui.set_shortcut_modifiers(settings.shortcut_modifiers as i32);
    ui.set_shortcut_label(
        shortcut_label_for(
            &settings.shortcut_key,
            settings.shortcut_modifiers,
            active_language,
        )
        .into(),
    );
    ui.set_shortcut_status(SharedString::default());
    tray.set_ui_language(active_language);

    tray.on_open_history({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                show_download_history(&ui);
            }
        }
    });

    tray.on_open_settings({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                show_settings(&ui);
            }
        }
    });

    tray.on_quit_requested({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                hide_bar(&ui);
            }
            if let Err(error) = slint::quit_event_loop() {
                eprintln!("Uygulama kapatılamadı: {error}");
            }
        }
    });

    ui.on_dismissed({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                on_escape(&ui);
            }
        }
    });

    ui.on_submitted({
        let weak = ui.as_weak();
        let handle = handle.clone();
        let yt = yt.clone();
        move |text| {
            if let Some(ui) = weak.upgrade() {
                on_submit(&ui, text.as_str(), &handle, &yt);
            }
        }
    });

    ui.on_option_chosen({
        let weak = ui.as_weak();
        let handle = handle.clone();
        let yt = yt.clone();
        let download_slots = Arc::clone(&download_slots);
        move |index| {
            if let Some(ui) = weak.upgrade() {
                start_download(&ui, index.max(0) as usize, &handle, &yt, &download_slots);
            }
        }
    });

    ui.on_download_clicked({
        let weak = ui.as_weak();
        move |index| {
            if let Some(ui) = weak.upgrade() {
                handle_download_row_click(&ui, index.max(0) as usize);
            }
        }
    });

    ui.on_settings_requested({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                show_settings(&ui);
            }
        }
    });

    ui.on_settings_saved({
        let weak = ui.as_weak();
        let active_shortcut = Arc::clone(&active_shortcut);
        let tray_weak = tray.as_weak();
        move |directory,
              format,
              quality,
              audio_format,
              audio_quality,
              subtitles,
              metadata,
              thumbnail,
              advanced_args,
              shortcut_key,
              shortcut_modifiers,
              language_preference| {
            if let Some(ui) = weak.upgrade() {
                if save_settings(
                    &ui,
                    SettingsForm {
                        directory: directory.as_str(),
                        format,
                        quality,
                        audio_format,
                        audio_quality,
                        subtitles,
                        metadata,
                        thumbnail,
                        advanced_args: advanced_args.as_str(),
                        shortcut_key: shortcut_key.as_str(),
                        shortcut_modifiers,
                        language_preference,
                    },
                ) {
                    if let Ok(code) = shortcut_code(shortcut_key.as_str(), shortcut_modifiers as u8)
                    {
                        active_shortcut.store(code, Ordering::Relaxed);
                    }
                    if let Some(tray) = tray_weak.upgrade() {
                        tray.set_ui_language(resolve_language(&with_state(|s| {
                            s.settings.language.clone()
                        })));
                    }
                }
            }
        }
    });

    ui.on_shortcut_captured({
        let weak = ui.as_weak();
        move |key, modifiers| {
            if let Some(ui) = weak.upgrade() {
                match normalize_shortcut_key(key.as_str()) {
                    Some(key) if modifiers > 0 => {
                        ui.set_shortcut_key(key.clone().into());
                        ui.set_shortcut_modifiers(modifiers);
                        ui.set_shortcut_label(
                            shortcut_label_for(&key, modifiers as u8, ui.get_ui_language()).into(),
                        );
                        ui.set_shortcut_status(localized(
                            &ui,
                            "Kısayol seçildi; kaydetmeyi unutmayın.",
                            "Shortcut selected; remember to save.",
                        ));
                    }
                    _ => ui.set_shortcut_status(localized(
                        &ui,
                        "Kısayol için Ctrl, Alt, Shift veya Windows tuşuyla birlikte desteklenen bir tuş seçin.",
                        "Choose a supported key together with Ctrl, Alt, Shift, or Windows.",
                    )),
                }
            }
        }
    });

    ui.on_settings_closed({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_settings_mode(false);
                ui.set_settings_status(SharedString::default());
                refresh_downloads(&ui);
            }
        }
    });

    ui.on_check_updates({
        let weak = ui.as_weak();
        let handle = handle.clone();
        let yt = yt.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                check_engine_updates(&ui, &handle, &yt);
            }
        }
    });

    ui.on_install_yt_dlp({
        let weak = ui.as_weak();
        let handle = handle.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                install_engine(&ui, &handle, InstallableEngine::YtDlp);
            }
        }
    });

    ui.on_install_ffmpeg({
        let weak = ui.as_weak();
        let handle = handle.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                install_engine(&ui, &handle, InstallableEngine::Ffmpeg);
            }
        }
    });

    ui.on_expand_requested({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                if ui.get_compact() {
                    expand_bar(&ui);
                }
            }
        }
    });

    ui.on_text_edited({
        let weak = ui.as_weak();
        move |text| {
            if let Some(ui) = weak.upgrade() {
                if matches!(ui.get_mode(), BarMode::Loading | BarMode::Options) {
                    with_state(|s| {
                        s.probe_generation += 1;
                        s.options.clear();
                    });
                    ui.set_options(empty_options());
                    ui.set_mode(BarMode::Input);
                }
                ui.set_status(describe_or_empty(text.as_str(), ui.get_ui_language()).into());
            }
        }
    });

    ui.on_height_changed({
        let weak = ui.as_weak();
        move |height| {
            if let Some(ui) = weak.upgrade() {
                if ui.window().is_visible() {
                    place_window(&ui, height);
                }
            }
        }
    });

    let weak = ui.as_weak();
    hotkey::spawn_shortcut_monitor(Arc::clone(&active_shortcut), move || {
        if let Err(error) = weak.upgrade_in_event_loop(|ui| toggle_bar(&ui)) {
            eprintln!("Çift Alt kısayolu arayüzü güncelleyemedi: {error}");
        }
    });

    slint::run_event_loop_until_quit()?;
    drop(rt);
    Ok(())
}

fn toggle_bar(ui: &BarWindow) {
    if with_state(|s| has_active_downloads(&s.downloads)) {
        if !ui.window().is_visible() {
            open_bar(ui);
            return;
        }
        if ui.get_history_mode() || ui.get_compact() {
            expand_bar(ui);
        }
        if !winutil::is_foreground(WINDOW_TITLE) && !winutil::force_foreground(WINDOW_TITLE) {
            eprintln!("İndirme arayüzü öne alınamadı.");
        }
        ui.set_shown(true);
        ui.invoke_focus_input();
        watch_focus(ui);
        return;
    }

    if should_hide_visible_window(
        ui.window().is_visible(),
        winutil::is_minimized(WINDOW_TITLE),
    ) {
        hide_bar(ui);
    } else {
        open_bar(ui);
    }
}

fn should_hide_visible_window(is_visible: bool, is_minimized: bool) -> bool {
    is_visible && !is_minimized
}

fn hide_bar(ui: &BarWindow) {
    FOCUS_TIMER.with(|t| t.stop());
    ui.set_history_mode(false);
    ui.set_settings_mode(false);
    ui.set_compact(false);
    ui.set_mode(BarMode::Input);
    ui.set_options(empty_options());
    let _ = ui.hide();
}

fn show_download_history(ui: &BarWindow) {
    let was_visible = ui.window().is_visible();
    FOCUS_TIMER.with(|t| t.stop());
    ui.set_settings_mode(false);
    ui.set_history_mode(true);
    ui.set_compact(false);
    ui.set_mode(BarMode::Input);
    ui.set_options(empty_options());
    ui.set_status(SharedString::default());
    refresh_downloads(ui);

    if !was_visible {
        ui.set_shown(false);
        if ui.show().is_err() {
            return;
        }
    }

    place_window(ui, ui.get_bar_height());
    if !winutil::force_foreground(WINDOW_TITLE) {
        eprintln!("İndirme geçmişi penceresi öne alınamadı.");
    }
    ui.set_shown(true);
    watch_focus(ui);
}

fn show_settings(ui: &BarWindow) {
    show_download_history(ui);
    let settings = with_state(|s| s.settings.clone());
    ui.set_settings_mode(true);
    let yt_dlp_installed = find_tool_binary("yt-dlp").is_some();
    let ffmpeg_installed = find_tool_binary("ffmpeg").is_some();
    let engine_operation_in_progress = with_state(|s| s.engine_operation_in_progress);
    ui.set_yt_dlp_installed(yt_dlp_installed);
    ui.set_ffmpeg_installed(ffmpeg_installed);
    ui.set_engine_operation_in_progress(engine_operation_in_progress);
    ui.set_settings_status(if engine_operation_in_progress {
        localized(
            ui,
            "Bir motor işlemi sürüyor.",
            "An engine operation is in progress.",
        )
    } else if yt_dlp_installed && ffmpeg_installed {
        localized(ui, "İki motor da algılandı.", "Both engines are detected.")
    } else {
        localized(
            ui,
            "Eksik araçları buradan ayrı ayrı yükleyebilirsiniz.",
            "Install missing tools here, each separately.",
        )
    });
    ui.set_download_directory(settings.download_directory.into());
    ui.set_preferred_format_index(format_index(&settings.preferred_format));
    ui.set_default_quality_index(quality_index(&settings.default_quality));
    ui.set_audio_format_index(audio_format_index(&settings.audio_format));
    ui.set_audio_quality_index(audio_quality_index(&settings.audio_quality));
    ui.set_subtitle_mode_index(subtitle_index(&settings.subtitle_mode));
    ui.set_embed_metadata_index(if settings.embed_metadata { 1 } else { 0 });
    ui.set_embed_thumbnail_index(if settings.embed_thumbnail { 1 } else { 0 });
    ui.set_advanced_args(settings.advanced_args.into());
    ui.set_shortcut_key(settings.shortcut_key.clone().into());
    ui.set_shortcut_modifiers(settings.shortcut_modifiers as i32);
    ui.set_shortcut_label(
        shortcut_label_for(
            &settings.shortcut_key,
            settings.shortcut_modifiers,
            ui.get_ui_language(),
        )
        .into(),
    );
    ui.set_shortcut_status(SharedString::default());
    ui.set_language_preference_index(language_preference_index(&settings.language));
    ui.set_settings_status(localized(
        ui,
        "yt-dlp burada güncellenir; ffmpeg'i sistem paket yöneticisinden güncelleyin.",
        "Update yt-dlp here; update ffmpeg through your system package manager.",
    ));
    place_window(ui, ui.get_bar_height());
}

fn expand_bar(ui: &BarWindow) {
    with_state(|s| {
        s.probe_generation += 1;
        s.options.clear();
    });
    ui.set_history_mode(false);
    ui.set_settings_mode(false);
    ui.set_compact(false);
    ui.set_options(empty_options());
    ui.set_mode(BarMode::Input);
    ui.set_status(SharedString::default());
    refresh_downloads(ui);
    ui.invoke_focus_input();
}

fn on_escape(ui: &BarWindow) {
    match ui.get_mode() {
        BarMode::Loading | BarMode::Options => reset_to_input(ui),
        _ => hide_bar(ui),
    }
}

fn reset_to_input(ui: &BarWindow) {
    with_state(|s| {
        s.probe_generation += 1;
        s.options.clear();
    });
    ui.set_options(empty_options());
    ui.set_mode(BarMode::Input);
    ui.set_status(describe_or_empty(ui.get_link().as_str(), ui.get_ui_language()).into());
}

fn open_bar(ui: &BarWindow) {
    ui.set_shown(false);
    ui.set_history_mode(false);
    ui.set_settings_mode(false);
    ui.set_compact(false);

    let mut link = String::new();
    if let Ok(mut cb) = arboard::Clipboard::new() {
        if let Ok(text) = cb.get_text() {
            if classify(&text).is_some() {
                link = text.trim().to_string();
            }
        }
    }
    with_state(|s| {
        s.probe_generation += 1;
        s.options.clear();
    });
    ui.set_options(empty_options());
    ui.set_mode(BarMode::Input);
    ui.set_status(if link.is_empty() {
        String::new().into()
    } else {
        describe(&link, ui.get_ui_language()).into()
    });
    ui.set_link(link.into());
    refresh_downloads(ui);

    if ui.show().is_err() {
        return;
    }

    place_window(ui, ui.get_bar_height());
    winutil::force_foreground(WINDOW_TITLE);
    ui.invoke_focus_input();

    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(16), move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_shown(true);
            if !winutil::is_foreground(WINDOW_TITLE) && !winutil::force_foreground(WINDOW_TITLE) {
                eprintln!("Uygulama penceresi öne alınamadı.");
            }
            ui.invoke_focus_input();
            watch_focus(&ui);
        }
    });
}

fn place_window(ui: &BarWindow, logical_height: f32) {
    let sf = ui.window().scale_factor();
    let w = (BAR_WIDTH * sf).round() as u32;
    let h = (logical_height * sf).round() as u32;
    let (left, _top, right, bottom) = winutil::work_area();
    let x = left + ((right - left) - w as i32) / 2;
    let y = bottom - h as i32 - (BOTTOM_MARGIN * sf).round() as i32;
    ui.window().set_size(slint::PhysicalSize::new(w, h));
    ui.window().set_position(slint::PhysicalPosition::new(x, y));
}

fn watch_focus(ui: &BarWindow) {
    let weak = ui.as_weak();
    let opened = Instant::now();
    let mut lost_focus_during_work = false;
    let mut has_been_foreground = winutil::is_foreground(WINDOW_TITLE);
    FOCUS_TIMER.with(|t| {
        t.start(slint::TimerMode::Repeated, FOCUS_POLL, move || {
            let Some(ui) = weak.upgrade() else { return };
            if winutil::is_foreground(WINDOW_TITLE) {
                has_been_foreground = true;
                lost_focus_during_work = false;
            } else {
                let downloading = with_state(|s| {
                    s.downloads.iter().any(|download| {
                        matches!(
                            &download.state,
                            DownloadState::Queued | DownloadState::Downloading
                        )
                    })
                });
                if ui.get_mode() == BarMode::Loading || downloading {
                    lost_focus_during_work = true;
                    if downloading && opened.elapsed() > FOCUS_GRACE && !ui.get_settings_mode() {
                        let was_history_mode = ui.get_history_mode();
                        if was_history_mode {
                            ui.set_history_mode(false);
                        }
                        if !ui.get_compact() {
                            ui.set_compact(true);
                        }
                        if was_history_mode {
                            refresh_downloads(&ui);
                        }
                    }
                } else if has_been_foreground
                    && opened.elapsed() > FOCUS_GRACE
                    && !lost_focus_during_work
                {
                    hide_bar(&ui);
                }
            }
        });
    });
}

fn on_submit(ui: &BarWindow, text: &str, rt: &Handle, yt: &YtDlp) {
    if with_state(|s| s.engine_operation_in_progress) {
        ui.set_status(localized(
            ui,
            "Motor işlemi sürerken yeni işlem başlatılamaz.",
            "Cannot start a new operation while an engine task is running.",
        ));
        return;
    }
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    match classify(text) {
        None => ui.set_status(localized(
            ui,
            "Bu bir link gibi görünmüyor",
            "This doesn't look like a link",
        )),
        Some(LinkKind::Media) => match configured_ytdlp(yt) {
            Ok(yt) => start_probe(ui, text.to_string(), rt, yt),
            Err(error) => ui.set_status(
                format!(
                    "{}: {error}",
                    localized(ui, "yt-dlp ayarları geçersiz", "Invalid yt-dlp settings")
                )
                .into(),
            ),
        },
        Some(LinkKind::Magnet | LinkKind::TorrentFile) => ui.set_status(localized(
            ui,
            "Torrent desteği sonraki adımda",
            "Torrent support is coming later",
        )),
        Some(LinkKind::Spotify(_)) => ui.set_status(localized(
            ui,
            "Spotify desteği sonraki adımda",
            "Spotify support is coming later",
        )),
        Some(LinkKind::DirectFile) => prepare_direct_file(ui, text.to_string()),
    }
}

fn prepare_direct_file(ui: &BarWindow, url: String) {
    let title = suggested_filename(&url);
    let option = QualityOption {
        label: "Orijinal dosya".to_string(),
        args: Vec::new(),
    };
    with_state(|s| {
        s.url = url;
        s.title = title.clone();
        s.options = vec![option];
        s.current_thumbnail = None;
    });
    ui.set_options(ModelRc::new(VecModel::from(vec![localized(
        ui,
        "Orijinal dosya",
        "Original file",
    )])));
    ui.set_selected(0);
    ui.set_status(title.into());
    ui.set_mode(BarMode::Options);
}

fn start_probe(ui: &BarWindow, url: String, rt: &Handle, yt: YtDlp) {
    let gen = with_state(|s| {
        s.probe_generation += 1;
        s.url = url.clone();
        s.current_thumbnail = None;
        s.probe_generation
    });
    ui.set_mode(BarMode::Loading);
    ui.set_status(localized(
        ui,
        "Bilgi alınıyor...",
        "Fetching media information...",
    ));

    let weak = ui.as_weak();
    rt.spawn(async move {
        let result = yt.probe(&url).await;
        let _ = weak.upgrade_in_event_loop(move |ui| on_probe_done(&ui, gen, result));
    });
}

fn on_probe_done(ui: &BarWindow, gen: u64, result: Result<MediaInfo, YtDlpError>) {
    if with_state(|s| s.probe_generation) != gen {
        return;
    }
    match result {
        Err(e) => {
            let raw = match &e {
                YtDlpError::Failed(s) => s.clone(),
                other => other.to_string(),
            };
            ui.set_mode(BarMode::Input);
            ui.set_status(
                format!(
                    "{}: {}",
                    localized(ui, "Çözümlenemedi", "Could not resolve"),
                    short_error(&raw)
                )
                .into(),
            );
        }
        Ok(info) if info.is_playlist() => {
            ui.set_mode(BarMode::Input);
            let status = if ui.get_ui_language() == 1 {
                format!(
                    "Playlist ({} items); playlist support is coming later",
                    info.entries.len()
                )
            } else {
                format!(
                    "Oynatma listesi ({} öğe), liste desteği sonraki adımda",
                    info.entries.len()
                )
            };
            ui.set_status(status.into());
        }
        Ok(info) => {
            let mut opts = quality_options(&info);
            let (preferred_format, default_quality, audio_format, audio_quality) =
                with_state(|s| {
                    (
                        s.settings.preferred_format.clone(),
                        s.settings.default_quality.clone(),
                        s.settings.audio_format.clone(),
                        s.settings.audio_quality.clone(),
                    )
                });
            for option in &mut opts {
                apply_preferred_format(option, &preferred_format);
                apply_audio_preferences(option, &audio_format, &audio_quality);
            }
            let selected = default_option_index(&opts, &default_quality);
            let labels: Vec<SharedString> = opts
                .iter()
                .map(|o| SharedString::from(localize_quality_label(&o.label, ui.get_ui_language())))
                .collect();
            let title = info.title.clone().unwrap_or_else(|| {
                if ui.get_ui_language() == 1 {
                    "(untitled)".to_string()
                } else {
                    "(başlıksız)".to_string()
                }
            });
            let status = match info.duration {
                Some(d) => format!("{title} · {}", fmt_duration(d)),
                None => title.clone(),
            };
            let thumbnail = info.thumbnail.clone();
            with_state(|s| {
                s.options = opts;
                s.title = title;
                s.current_thumbnail = thumbnail;
            });
            ui.set_options(ModelRc::new(VecModel::from(labels)));
            ui.set_selected(selected as i32);
            ui.set_status(status.into());
            ui.set_mode(BarMode::Options);
        }
    }
}

fn start_download(
    ui: &BarWindow,
    index: usize,
    rt: &Handle,
    yt: &YtDlp,
    download_slots: &Arc<Semaphore>,
) {
    if with_state(|s| s.engine_operation_in_progress) {
        ui.set_status(localized(
            ui,
            "Motor işlemi sürerken indirme başlatılamaz.",
            "Cannot start a download while an engine task is running.",
        ));
        return;
    }
    let picked = with_state(|s| {
        s.options.get(index).cloned().map(|o| {
            (
                s.url.clone(),
                s.title.clone(),
                o,
                s.current_thumbnail.clone(),
            )
        })
    });
    let Some((url, title, option, thumbnail_url)) = picked else {
        return;
    };
    let direct_file = classify(&url) == Some(LinkKind::DirectFile);
    let yt = if direct_file {
        None
    } else {
        match configured_ytdlp(yt) {
            Ok(yt) => Some(yt),
            Err(error) => {
                ui.set_status(
                    format!(
                        "{}: {error}",
                        localized(ui, "yt-dlp ayarları geçersiz", "Invalid yt-dlp settings")
                    )
                    .into(),
                );
                return;
            }
        }
    };
    let quality = option.label.clone();
    let format = selected_format(&option);

    let id = with_state(|s| {
        let id = s.next_download_id;
        s.next_download_id += 1;
        s.downloads.push(DownloadEntry {
            id,
            title,
            quality,
            format,
            progress: 0.0,
            speed: String::new(),
            eta: String::new(),
            state: DownloadState::Queued,
            hide_from_normal_view: false,
            file_path: None,
            abort_handle: None,
            thumbnail: None,
        });
        id
    });
    ui.set_compact(true);
    refresh_downloads(ui);

    let dir = with_state(|s| PathBuf::from(&s.settings.download_directory));
    let weak = ui.as_weak();
    if let Some(thumbnail_url) = thumbnail_url {
        let thumbnail_weak = weak.clone();
        rt.spawn(async move {
            match fetch_thumbnail(&thumbnail_url).await {
                Ok(pixel_buffer) => {
                    if let Err(error) = thumbnail_weak.upgrade_in_event_loop(move |ui| {
                        let thumbnail = Image::from_rgba8(pixel_buffer);
                        with_state(|s| {
                            if let Some(download) =
                                s.downloads.iter_mut().find(|download| download.id == id)
                            {
                                download.thumbnail = Some(thumbnail);
                            }
                        });
                        refresh_downloads(&ui);
                    }) {
                        eprintln!("Video küçük resmi arayüze aktarılamadı: {error}");
                    }
                }
                Err(error) => eprintln!("Video küçük resmi alınamadı: {error}"),
            }
        });
    }

    let download_slots = Arc::clone(download_slots);
    let task = rt.spawn(async move {
        let permit = match download_slots.acquire_owned().await {
            Ok(permit) => permit,
            Err(error) => {
                let message = error.to_string();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    on_download_done(&ui, id, Err(message));
                });
                return;
            }
        };
        let _ = weak.upgrade_in_event_loop(move |ui| on_download_started(&ui, id));

        let progress_weak = weak.clone();
        let result = if direct_file {
            download_direct(&url, &dir, move |p: Progress| {
                let _ = progress_weak.upgrade_in_event_loop(move |ui| on_progress(&ui, id, &p));
            })
            .await
            .map_err(|error| short_error(&error.to_string()))
        } else {
            yt.expect("media downloads require yt-dlp")
                .download(&url, &dir, &option, move |p: Progress| {
                    let _ = progress_weak.upgrade_in_event_loop(move |ui| on_progress(&ui, id, &p));
                })
                .await
                .map_err(|error| {
                    let raw = match error {
                        YtDlpError::Failed(message) => message,
                        other => other.to_string(),
                    };
                    short_error(&raw)
                })
        };
        let _ = weak.upgrade_in_event_loop(move |ui| on_download_done(&ui, id, result));
        drop(permit);
    });
    let abort_handle = task.abort_handle();
    with_state(|s| {
        if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) {
            download.abort_handle = Some(abort_handle);
        }
    });
}

fn normalize_shortcut_key(key: &str) -> Option<String> {
    if key == " " || key.eq_ignore_ascii_case("space") {
        return Some("Space".into());
    }

    let key = key.trim();
    if key.eq_ignore_ascii_case("DoubleAlt") {
        return Some("DoubleAlt".into());
    }
    if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(key.to_ascii_uppercase());
    }

    let upper = key.to_ascii_uppercase();
    for (normalized, canonical) in [
        ("BACKSPACE", "Backspace"),
        ("TAB", "Tab"),
        ("RETURN", "Return"),
        ("PAGEUP", "PageUp"),
        ("PAGEDOWN", "PageDown"),
        ("END", "End"),
        ("HOME", "Home"),
        ("LEFTARROW", "LeftArrow"),
        ("UPARROW", "UpArrow"),
        ("RIGHTARROW", "RightArrow"),
        ("DOWNARROW", "DownArrow"),
        ("INSERT", "Insert"),
        ("DELETE", "Delete"),
    ] {
        if upper == normalized {
            return Some(canonical.into());
        }
    }
    if let Some(number) = upper.strip_prefix('F') {
        if let Ok(number) = number.parse::<u8>() {
            if (1..=24).contains(&number) {
                return Some(format!("F{number}"));
            }
        }
    }
    None
}

fn shortcut_code(key: &str, modifiers: u8) -> Result<u32, String> {
    if key == "DoubleAlt" && modifiers == 0 {
        return Ok(hotkey::DOUBLE_ALT);
    }
    if modifiers == 0 || modifiers & !0x0F != 0 {
        return Err("en az bir değiştirici tuş (Ctrl, Alt, Shift veya Win) gerekli".into());
    }

    let key = normalize_shortcut_key(key).ok_or_else(|| "desteklenmeyen tuş".to_string())?;
    let virtual_key = match key.as_str() {
        "Space" => 0x20,
        "Backspace" => 0x08,
        "Tab" => 0x09,
        "Return" => 0x0D,
        "PageUp" => 0x21,
        "PageDown" => 0x22,
        "End" => 0x23,
        "Home" => 0x24,
        "LeftArrow" => 0x25,
        "UpArrow" => 0x26,
        "RightArrow" => 0x27,
        "DownArrow" => 0x28,
        "Insert" => 0x2D,
        "Delete" => 0x2E,
        key if key.starts_with('F') => {
            0x70 + key[1..].parse::<u16>().map_err(|_| "geçersiz F tuşu")? - 1
        }
        key if key.len() == 1 => key.as_bytes()[0] as u16,
        _ => return Err("desteklenmeyen tuş".into()),
    };
    Ok(hotkey::encode_shortcut(virtual_key, modifiers))
}

fn shortcut_label(key: &str, modifiers: u8) -> String {
    if key == "DoubleAlt" {
        return "Alt (çift basış)".into();
    }
    let mut parts: Vec<String> = Vec::new();
    if modifiers & hotkey::MOD_CONTROL != 0 {
        parts.push("Ctrl".into());
    }
    if modifiers & hotkey::MOD_ALT != 0 {
        parts.push("Alt".into());
    }
    if modifiers & hotkey::MOD_SHIFT != 0 {
        parts.push("Shift".into());
    }
    if modifiers & hotkey::MOD_WIN != 0 {
        parts.push("Win".into());
    }
    parts.push(if key == "Space" {
        "Space".to_string()
    } else {
        key.to_string()
    });
    parts.join(" + ")
}

fn shortcut_label_for(key: &str, modifiers: u8, language: i32) -> String {
    if language == 1 && key == "DoubleAlt" {
        "Alt (double press)".into()
    } else {
        shortcut_label(key, modifiers)
    }
}

fn downloads_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Downloads"))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn empty_options() -> ModelRc<SharedString> {
    ModelRc::new(VecModel::<SharedString>::default())
}

fn fmt_duration(secs: f64) -> String {
    let total = secs.max(0.0).round() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn short_error(msg: &str) -> String {
    let lines: Vec<&str> = msg
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let line = lines
        .iter()
        .rev()
        .find(|l| l.starts_with("ERROR"))
        .or(lines.last())
        .copied()
        .unwrap_or("bilinmeyen hata");
    let line = line.trim_start_matches("ERROR:").trim();
    let mut out: String = line.chars().take(110).collect();
    if line.chars().count() > 110 {
        out.push('…');
    }
    out
}

fn describe_or_empty(text: &str, language: i32) -> String {
    if text.trim().is_empty() {
        String::new()
    } else {
        describe(text, language)
    }
}

fn describe(text: &str, language: i32) -> String {
    match classify(text) {
        None => if language == 1 {
            "This doesn't look like a link"
        } else {
            "Bu bir link gibi görünmüyor"
        }
        .into(),
        Some(LinkKind::Magnet) => if language == 1 {
            "Magnet link -> qBittorrent"
        } else {
            "Magnet linki -> qBittorrent"
        }
        .into(),
        Some(LinkKind::TorrentFile) => if language == 1 {
            "Torrent file -> qBittorrent"
        } else {
            "Torrent dosyası -> qBittorrent"
        }
        .into(),
        Some(LinkKind::Spotify(kind)) => {
            let label = match (language, kind) {
                (1, SpotifyKind::Track) => "Track",
                (1, SpotifyKind::Album) => "Album",
                (1, SpotifyKind::Playlist) => "Playlist",
                (1, SpotifyKind::Artist) => "Artist",
                (1, SpotifyKind::Episode) => "Episode",
                (1, SpotifyKind::Show) => "Show",
                (1, SpotifyKind::Other) => "Link",
                (_, SpotifyKind::Track) => "Parça",
                (_, SpotifyKind::Album) => "Albüm",
                (_, SpotifyKind::Playlist) => "Çalma listesi",
                (_, SpotifyKind::Artist) => "Sanatçı",
                (_, SpotifyKind::Episode) => "Bölüm",
                (_, SpotifyKind::Show) => "Program",
                (_, SpotifyKind::Other) => "Bağlantı",
            };
            format!("Spotify ({label})")
        }
        Some(LinkKind::DirectFile) => if language == 1 {
            "Direct file"
        } else {
            "Doğrudan dosya"
        }
        .into(),
        Some(LinkKind::Media) => if language == 1 {
            "Video / audio link (yt-dlp)"
        } else {
            "Video / ses bağlantısı (yt-dlp)"
        }
        .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        apply_audio_preferences, apply_preferred_format, decode_thumbnail, default_option_index,
        find_named_executable, has_active_downloads, is_download_visible,
        language_preference_index, language_preference_value, localize_quality_label,
        migrate_default_quality, normalize_shortcut_key, parse_advanced_args, selected_format,
        shortcut_code, shortcut_label, should_hide_visible_window, AppSettings, DownloadEntry,
        DownloadState, QualityOption,
    };
    use crate::hotkey;
    use std::fs;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn winget_package_binary_lookup_finds_nested_executable_within_depth() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("alt2-tool-lookup-{}-{unique}", std::process::id()));
        let bin = root.join("package").join("bin");
        fs::create_dir_all(&bin).unwrap();
        let executable = bin.join("ffmpeg.exe");
        fs::write(&executable, b"test executable").unwrap();

        assert_eq!(
            find_named_executable(&root, "ffmpeg.exe", 2),
            Some(executable.clone())
        );
        assert!(find_named_executable(&root, "ffmpeg.exe", 1).is_none());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn language_preference_defaults_to_system_and_maps_values() {
        let settings: AppSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.language, "auto");
        assert_eq!(language_preference_index("auto"), 0);
        assert_eq!(language_preference_index("tr"), 1);
        assert_eq!(language_preference_index("en"), 2);
        assert_eq!(language_preference_value(0), "auto");
        assert_eq!(language_preference_value(1), "tr");
        assert_eq!(language_preference_value(2), "en");
        assert_eq!(language_preference_value(99), "auto");
    }

    #[test]
    fn quality_labels_follow_the_active_language() {
        assert_eq!(
            localize_quality_label("En iyi kalite (otomatik)", 1),
            "Best quality (automatic)"
        );
        assert_eq!(
            localize_quality_label("Sadece ses (MP3)", 1),
            "Audio only (MP3)"
        );
        assert_eq!(localize_quality_label("1080p (mp4)", 1), "1080p (mp4)");
        assert_eq!(
            localize_quality_label("En iyi kalite (otomatik)", 0),
            "En iyi kalite (otomatik)"
        );
    }

    #[test]
    fn terminal_downloads_remain_visible_in_history() {
        let download = DownloadEntry {
            id: 1,
            title: "Video".into(),
            quality: "1080p (mp4)".into(),
            format: "MP4".into(),
            progress: 1.0,
            speed: String::new(),
            eta: String::new(),
            state: DownloadState::Completed,
            hide_from_normal_view: true,
            file_path: Some(PathBuf::from("video.mp4")),
            abort_handle: None,
            thumbnail: None,
        };

        assert!(!is_download_visible(&download, false));
        assert!(is_download_visible(&download, true));
    }

    #[test]
    fn selected_format_uses_the_requested_container() {
        let video = QualityOption {
            label: "1080p (mp4)".into(),
            args: vec!["--merge-output-format".into(), "mp4".into()],
        };
        let audio = QualityOption {
            label: "Sadece ses (MP3)".into(),
            args: vec!["--audio-format".into(), "mp3".into()],
        };

        assert_eq!(selected_format(&video), "MP4");
        assert_eq!(selected_format(&audio), "MP3");
    }

    #[test]
    fn preferred_video_format_updates_the_option_args_and_label() {
        let mut option = QualityOption {
            label: "1080p (mp4)".into(),
            args: vec![
                "-f".into(),
                "selector".into(),
                "--merge-output-format".into(),
                "mp4".into(),
            ],
        };
        apply_preferred_format(&mut option, "WEBM");

        assert_eq!(option.label, "1080p (WEBM)");
        assert_eq!(selected_format(&option), "WEBM");
    }

    #[test]
    fn default_quality_selects_matching_resolution_or_nearest_available() {
        let options = vec![
            QualityOption {
                label: "En iyi kalite (MP4)".into(),
                args: Vec::new(),
            },
            QualityOption {
                label: "1080p (MP4)".into(),
                args: Vec::new(),
            },
            QualityOption {
                label: "720p (MP4)".into(),
                args: Vec::new(),
            },
        ];

        assert_eq!(default_option_index(&options, "720p"), 2);
        assert_eq!(default_option_index(&options, "480p"), 2);
    }

    #[test]
    fn default_quality_uses_the_best_available_resolution_at_or_below_the_target() {
        let options = vec![
            QualityOption {
                label: "En iyi kalite (MP4)".into(),
                args: Vec::new(),
            },
            QualityOption {
                label: "2160p (MP4)".into(),
                args: Vec::new(),
            },
            QualityOption {
                label: "1080p (MP4)".into(),
                args: Vec::new(),
            },
            QualityOption {
                label: "720p (MP4)".into(),
                args: Vec::new(),
            },
            QualityOption {
                label: "Sadece ses (MP3)".into(),
                args: Vec::new(),
            },
        ];

        assert_eq!(default_option_index(&options, "1440p (2K)"), 2);
        assert_eq!(default_option_index(&options, "4320p (8K)"), 1);
        assert_eq!(default_option_index(&options, "Sadece ses"), 4);
    }

    #[test]
    fn audio_preferences_change_only_the_audio_option() {
        let mut audio = QualityOption {
            label: "Sadece ses (MP3)".into(),
            args: vec![
                "-x".into(),
                "--audio-format".into(),
                "mp3".into(),
                "--audio-quality".into(),
                "0".into(),
            ],
        };
        apply_audio_preferences(&mut audio, "OPUS", "192K");

        assert_eq!(audio.label, "Sadece ses (OPUS)");
        assert_eq!(selected_format(&audio), "OPUS");
        assert_eq!(
            audio.args,
            vec!["-x", "--audio-format", "opus", "--audio-quality", "192K"]
        );

        let mut video = QualityOption {
            label: "1080p (mp4)".into(),
            args: vec!["--merge-output-format".into(), "mp4".into()],
        };
        apply_audio_preferences(&mut video, "FLAC", "128K");
        assert_eq!(video.label, "1080p (mp4)");
        assert_eq!(video.args, vec!["--merge-output-format", "mp4"]);
    }

    #[test]
    fn removed_highest_available_preference_migrates_to_best_quality() {
        assert_eq!(migrate_default_quality("En yüksek mevcut"), "En iyi kalite");
        assert_eq!(migrate_default_quality("1080p"), "1080p");
    }

    #[test]
    fn advanced_options_preserve_each_line_and_reject_app_managed_flags() {
        assert_eq!(
            parse_advanced_args(
                "# comments are ignored\n--cookies\nC:\\My Cookies\\cookies.txt\n--proxy=http://localhost:8080"
            )
            .unwrap(),
            vec![
                "--cookies",
                "C:\\My Cookies\\cookies.txt",
                "--proxy=http://localhost:8080"
            ]
        );
        assert!(parse_advanced_args("--progress-template\ncustom").is_err());
        assert!(parse_advanced_args("--output=custom.mp4").is_err());
    }

    #[test]
    fn shortcut_capture_normalizes_keys_and_requires_a_modifier() {
        assert_eq!(normalize_shortcut_key("k").as_deref(), Some("K"));
        assert_eq!(
            normalize_shortcut_key("doublealt").as_deref(),
            Some("DoubleAlt")
        );
        assert_eq!(normalize_shortcut_key("F12").as_deref(), Some("F12"));
        assert_eq!(normalize_shortcut_key("Escape"), None);
        assert!(shortcut_code("K", 0).is_err());
        assert_eq!(
            shortcut_code("K", 1).unwrap(),
            hotkey::encode_shortcut(0x4B, 1)
        );
        let default_shortcut = normalize_shortcut_key("DoubleAlt").unwrap();
        assert_eq!(
            shortcut_code(&default_shortcut, 0).unwrap(),
            hotkey::DOUBLE_ALT
        );
        assert_eq!(
            shortcut_label("K", hotkey::MOD_CONTROL | hotkey::MOD_SHIFT),
            "Ctrl + Shift + K"
        );
    }

    #[test]
    fn minimized_windows_are_restored_instead_of_toggled_hidden() {
        assert!(should_hide_visible_window(true, false));
        assert!(!should_hide_visible_window(true, true));
        assert!(!should_hide_visible_window(false, false));
    }

    #[test]
    fn active_downloads_include_queued_and_downloading_items_only() {
        let make_download = |state| DownloadEntry {
            id: 1,
            title: "Video".into(),
            quality: "1080p".into(),
            format: "MP4".into(),
            progress: 0.0,
            speed: String::new(),
            eta: String::new(),
            state,
            hide_from_normal_view: false,
            file_path: None,
            abort_handle: None,
            thumbnail: None,
        };

        assert!(has_active_downloads(&[make_download(
            DownloadState::Queued
        )]));
        assert!(has_active_downloads(&[make_download(
            DownloadState::Downloading
        )]));
        assert!(!has_active_downloads(&[make_download(
            DownloadState::Cancelled
        )]));
        assert!(!has_active_downloads(&[make_download(
            DownloadState::Completed
        )]));
    }

    #[test]
    fn thumbnail_decode_resizes_to_a_small_preview() {
        let image = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            320,
            180,
            image::Rgba([20, 40, 60, 255]),
        ));
        let mut encoded = Cursor::new(Vec::new());
        image
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();

        let thumbnail = decode_thumbnail(encoded.into_inner()).unwrap();
        assert_eq!((thumbnail.width(), thumbnail.height()), (160, 90));
    }
}
