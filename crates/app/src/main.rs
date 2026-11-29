#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod hotkey;
mod winutil;

use dlbar_core::{
    classify, quality_options, LinkKind, MediaInfo, Progress, QualityOption, SpotifyKind, YtDlp,
    YtDlpError,
};
use serde::{Deserialize, Serialize};
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};
use std::cell::RefCell;
use std::fs;
use std::io::Cursor;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::runtime::Handle;
use tokio::sync::Semaphore;
use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
use windows_sys::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::Shell::{
    ILFindLastID, ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName,
};

slint::include_modules!();

const WINDOW_TITLE: &str = "DLBarWindow";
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct AppSettings {
    download_directory: String,
    preferred_format: String,
    default_quality: String,
    audio_format: String,
    audio_quality: String,
    subtitle_mode: String,
    embed_metadata: bool,
    embed_thumbnail: bool,
    advanced_args: String,
    shortcut_key: String,
    shortcut_modifiers: u8,
    language: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            download_directory: downloads_dir().to_string_lossy().into_owned(),
            preferred_format: PREFERRED_FORMATS[0].to_string(),
            default_quality: DEFAULT_QUALITIES[0].to_string(),
            audio_format: AUDIO_FORMATS[0].to_string(),
            audio_quality: AUDIO_QUALITIES[0].to_string(),
            subtitle_mode: SUBTITLE_OPTIONS[0].to_string(),
            embed_metadata: false,
            embed_thumbnail: false,
            advanced_args: String::new(),
            shortcut_key: "DoubleAlt".to_string(),
            shortcut_modifiers: 0,
            language: "auto".to_string(),
        }
    }
}

fn language_preference_value(index: i32) -> &'static str {
    match index {
        1 => "tr",
        2 => "en",
        _ => "auto",
    }
}

fn language_preference_index(preference: &str) -> i32 {
    match preference {
        "tr" => 1,
        "en" => 2,
        _ => 0,
    }
}

fn resolve_language(preference: &str) -> i32 {
    match preference {
        "tr" => 0,
        "en" => 1,
        _ => {
            let language_id = unsafe { GetUserDefaultUILanguage() } & 0x03ff;
            if language_id == 0x001f {
                0
            } else {
                1
            }
        }
    }
}

fn localized(ui: &BarWindow, turkish: &str, english: &str) -> SharedString {
    if ui.get_ui_language() == 1 {
        english.into()
    } else {
        turkish.into()
    }
}

fn localize_quality_label(label: &str, language: i32) -> String {
    if language != 1 {
        return label.to_string();
    }
    if let Some(suffix) = label.strip_prefix("En iyi kalite") {
        return format!(
            "Best quality{}",
            suffix.replace("(otomatik)", "(automatic)")
        );
    }
    if let Some(suffix) = label.strip_prefix("Sadece ses") {
        return format!("Audio only{suffix}");
    }
    label.to_string()
}

struct DownloadEntry {
    id: u64,
    title: String,
    quality: String,
    format: String,
    progress: f32,
    speed: String,
    eta: String,
    state: DownloadState,
    hide_from_normal_view: bool,
    file_path: Option<PathBuf>,
    abort_handle: Option<tokio::task::AbortHandle>,
    thumbnail: Option<Image>,
}

enum DownloadState {
    Queued,
    Downloading,
    Completed,
    Cancelled,
    Failed(String),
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
                    directory.as_str(),
                    format,
                    quality,
                    audio_format,
                    audio_quality,
                    subtitles,
                    metadata,
                    thumbnail,
                    advanced_args.as_str(),
                    shortcut_key.as_str(),
                    shortcut_modifiers,
                    language_preference,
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
        Some(LinkKind::DirectFile) => ui.set_status(localized(
            ui,
            "Doğrudan dosya desteği sonraki adımda",
            "Direct file support is coming later",
        )),
    }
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
    let yt = match configured_ytdlp(yt) {
        Ok(yt) => yt,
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
                    on_download_done(&ui, id, Err(message.into()));
                });
                return;
            }
        };
        let _ = weak.upgrade_in_event_loop(move |ui| on_download_started(&ui, id));

        let progress_weak = weak.clone();
        let result = yt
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
            });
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

fn on_download_started(ui: &BarWindow, id: u64) {
    with_state(|s| {
        if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) {
            if matches!(&download.state, DownloadState::Queued) {
                download.state = DownloadState::Downloading;
            }
        }
    });
    refresh_downloads(ui);
}

fn on_progress(ui: &BarWindow, id: u64, p: &Progress) {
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

fn on_download_done(ui: &BarWindow, id: u64, result: Result<PathBuf, String>) {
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

fn refresh_downloads(ui: &BarWindow) -> bool {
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

fn has_active_downloads(downloads: &[DownloadEntry]) -> bool {
    downloads.iter().any(|download| {
        matches!(
            &download.state,
            DownloadState::Queued | DownloadState::Downloading
        )
    })
}

fn schedule_compact_expiry_refresh(ui: &BarWindow, id: u64) {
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

fn is_download_visible(download: &DownloadEntry, history_mode: bool) -> bool {
    history_mode || !download.hide_from_normal_view
}

fn handle_download_row_click(ui: &BarWindow, index: usize) {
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

fn cancel_download(ui: &BarWindow, id: u64) {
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

fn open_download_path(path: PathBuf) {
    let path = if path.is_absolute() {
        path
    } else {
        downloads_dir().join(path)
    };
    if !path.is_file() {
        eprintln!("İndirilen dosya bulunamadı: {}", path.display());
        return;
    }

    if let Err(error) = std::thread::Builder::new()
        .name("open-download-folder".into())
        .spawn(move || {
            if let Err(error) = open_folder_and_select_file(&path) {
                eprintln!("İndirilen dosyanın klasörü açılamadı: {error}");
            }
        })
    {
        eprintln!("Dosya klasörü için görev başlatılamadı: {error}");
    }
}

struct Pidl(*mut ITEMIDLIST);

impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { ILFree(self.0) };
    }
}

fn open_folder_and_select_file(path: &Path) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Dosyanın üst klasörü bulunamadı".to_string())?;
    let file_wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let parent_wide: Vec<u16> = parent.as_os_str().encode_wide().chain(Some(0)).collect();

    unsafe {
        let initialized = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        if initialized < 0 {
            return Err(format!(
                "COM başlatılamadı (HRESULT 0x{:08X})",
                initialized as u32
            ));
        }

        let result = (|| {
            let mut folder_raw = std::ptr::null_mut();
            let folder_result = SHParseDisplayName(
                parent_wide.as_ptr(),
                std::ptr::null_mut(),
                &mut folder_raw,
                0,
                std::ptr::null_mut(),
            );
            if folder_result < 0 {
                return Err(format!(
                    "Klasör yolu çözümlenemedi (HRESULT 0x{:08X})",
                    folder_result as u32
                ));
            }
            if folder_raw.is_null() {
                return Err("Klasör yolu çözümlenemedi".into());
            }
            let folder = Pidl(folder_raw);

            let mut file_raw = std::ptr::null_mut();
            let file_result = SHParseDisplayName(
                file_wide.as_ptr(),
                std::ptr::null_mut(),
                &mut file_raw,
                0,
                std::ptr::null_mut(),
            );
            if file_result < 0 {
                return Err(format!(
                    "Dosya yolu çözümlenemedi (HRESULT 0x{:08X})",
                    file_result as u32
                ));
            }
            if file_raw.is_null() {
                return Err("Dosya yolu çözümlenemedi".into());
            }
            let file = Pidl(file_raw);
            let file_item = ILFindLastID(file.0);
            if file_item.is_null() {
                return Err("Dosya konumu çözümlenemedi".into());
            }
            let items = [file_item as *const ITEMIDLIST];
            let open_result = SHOpenFolderAndSelectItems(folder.0, 1, items.as_ptr(), 0);
            if open_result < 0 {
                return Err(format!(
                    "Dosya Explorer'da seçilemedi (HRESULT 0x{:08X})",
                    open_result as u32
                ));
            }
            Ok(())
        })();

        CoUninitialize();
        result
    }
}

async fn fetch_thumbnail(url: &str) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let url = reqwest::Url::parse(url).map_err(|error| error.to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("Küçük resim bağlantısı HTTP(S) değil".into());
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent("DLBar/0.1")
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "Sunucu küçük resmi döndürmedi: {}",
            response.status()
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_THUMBNAIL_BYTES as u64)
    {
        return Err("Küçük resim boyutu sınırı aşıyor".into());
    }
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    if bytes.len() > MAX_THUMBNAIL_BYTES {
        return Err("Küçük resim boyutu sınırı aşıyor".into());
    }

    tokio::task::spawn_blocking(move || decode_thumbnail(bytes.to_vec()))
        .await
        .map_err(|error| error.to_string())?
}

fn decode_thumbnail(bytes: Vec<u8>) -> Result<SharedPixelBuffer<Rgba8Pixel>, String> {
    let reader = image::ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    let (width, height) = reader
        .into_dimensions()
        .map_err(|error| error.to_string())?;
    if width == 0
        || height == 0
        || width > MAX_THUMBNAIL_DIMENSION
        || height > MAX_THUMBNAIL_DIMENSION
    {
        return Err("Küçük resim boyutları desteklenmiyor".into());
    }

    let thumbnail = image::load_from_memory(&bytes)
        .map_err(|error| error.to_string())?
        .thumbnail(160, 90)
        .to_rgba8();
    Ok(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        thumbnail.as_raw(),
        thumbnail.width(),
        thumbnail.height(),
    ))
}

fn load_settings() -> AppSettings {
    let path = match settings_file_path() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Ayar dosyası konumu belirlenemedi: {error}");
            return AppSettings::default();
        }
    };

    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return AppSettings::default()
        }
        Err(error) => {
            eprintln!("Ayar dosyası okunamadı: {error}");
            return AppSettings::default();
        }
    };

    match serde_json::from_str::<AppSettings>(&contents) {
        Ok(mut settings) => {
            if settings.download_directory.trim().is_empty() {
                settings.download_directory = AppSettings::default().download_directory;
            } else if let Ok(directory) = absolute_download_directory(&settings.download_directory)
            {
                settings.download_directory = directory.to_string_lossy().into_owned();
            } else {
                eprintln!(
                    "Ayar dosyasındaki indirme konumu çözümlenemedi; varsayılan kullanılacak."
                );
                settings.download_directory = AppSettings::default().download_directory;
            }
            if !PREFERRED_FORMATS.contains(&settings.preferred_format.as_str()) {
                eprintln!("Ayar dosyasındaki video biçimi geçersiz; MP4 kullanılacak.");
                settings.preferred_format = PREFERRED_FORMATS[0].to_string();
            }
            if settings.default_quality == "En yüksek mevcut" {
                settings.default_quality =
                    migrate_default_quality(&settings.default_quality).into();
            }
            if !DEFAULT_QUALITIES.contains(&settings.default_quality.as_str()) {
                eprintln!("Ayar dosyasındaki kalite tercihi geçersiz; en iyi kalite kullanılacak.");
                settings.default_quality = DEFAULT_QUALITIES[0].to_string();
            }
            if !AUDIO_FORMATS.contains(&settings.audio_format.as_str()) {
                eprintln!("Ayar dosyasındaki ses biçimi geçersiz; MP3 kullanılacak.");
                settings.audio_format = AUDIO_FORMATS[0].to_string();
            }
            if !AUDIO_QUALITIES.contains(&settings.audio_quality.as_str()) {
                eprintln!("Ayar dosyasındaki ses kalitesi geçersiz; en iyi kalite kullanılacak.");
                settings.audio_quality = AUDIO_QUALITIES[0].to_string();
            }
            if !SUBTITLE_OPTIONS.contains(&settings.subtitle_mode.as_str()) {
                eprintln!("Ayar dosyasındaki altyazı tercihi geçersiz; kapalı kullanılacak.");
                settings.subtitle_mode = SUBTITLE_OPTIONS[0].to_string();
            }
            if let Err(error) = parse_advanced_args(&settings.advanced_args) {
                eprintln!("Ayar dosyasındaki gelişmiş yt-dlp seçenekleri geçersiz: {error}");
                settings.advanced_args.clear();
            }
            if shortcut_code(&settings.shortcut_key, settings.shortcut_modifiers).is_err() {
                eprintln!("Ayar dosyasındaki kısayol geçersiz; çift Alt kullanılacak.");
                settings.shortcut_key = "DoubleAlt".into();
                settings.shortcut_modifiers = 0;
            }
            if !matches!(settings.language.as_str(), "auto" | "tr" | "en") {
                eprintln!("Ayar dosyasındaki dil tercihi geçersiz; sistem dili kullanılacak.");
                settings.language = "auto".into();
            }
            settings
        }
        Err(error) => {
            eprintln!("Ayar dosyası çözümlenemedi: {error}");
            AppSettings::default()
        }
    }
}

fn settings_file_path() -> Result<PathBuf, String> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|path| path.join("DLBar").join("settings.json"))
        .ok_or_else(|| "APPDATA ortam değişkeni tanımlı değil".to_string())
}

fn save_settings(
    ui: &BarWindow,
    directory: &str,
    format: i32,
    quality: i32,
    audio_format: i32,
    audio_quality: i32,
    subtitles: i32,
    metadata: i32,
    thumbnail: i32,
    advanced_args: &str,
    shortcut_key: &str,
    shortcut_modifiers: i32,
    language_preference: i32,
) -> bool {
    let directory = directory.trim();
    if directory.is_empty() {
        ui.set_settings_status(localized(
            ui,
            "İndirme konumu boş bırakılamaz.",
            "Download location cannot be empty.",
        ));
        return false;
    }

    let directory_path = match absolute_download_directory(directory) {
        Ok(path) => path,
        Err(error) => {
            ui.set_settings_status(
                format!(
                    "{}: {error}",
                    localized(
                        ui,
                        "İndirme konumu çözümlenemedi",
                        "Could not resolve download location"
                    )
                )
                .into(),
            );
            return false;
        }
    };
    if let Err(error) = fs::create_dir_all(&directory_path) {
        ui.set_settings_status(
            format!(
                "{}: {error}",
                localized(ui, "Klasör oluşturulamadı", "Could not create folder")
            )
            .into(),
        );
        return false;
    }
    if !directory_path.is_dir() {
        ui.set_settings_status(localized(
            ui,
            "İndirme konumu bir klasör olmalı.",
            "Download location must be a folder.",
        ));
        return false;
    }
    if let Err(error) = parse_advanced_args(advanced_args) {
        ui.set_settings_status(
            format!(
                "{}: {error}",
                localized(
                    ui,
                    "Gelişmiş seçenek kabul edilmedi",
                    "Invalid advanced options"
                )
            )
            .into(),
        );
        return false;
    }
    let Some(shortcut_key) = normalize_shortcut_key(shortcut_key) else {
        ui.set_settings_status(localized(
            ui,
            "Kısayol tuşu geçersiz.",
            "Invalid shortcut key.",
        ));
        return false;
    };
    let shortcut_modifiers = shortcut_modifiers.clamp(0, 15) as u8;
    if let Err(error) = shortcut_code(&shortcut_key, shortcut_modifiers) {
        ui.set_settings_status(
            format!(
                "{}: {error}",
                localized(ui, "Kısayol geçersiz", "Invalid shortcut")
            )
            .into(),
        );
        return false;
    }

    let settings = AppSettings {
        download_directory: directory_path.to_string_lossy().into_owned(),
        preferred_format: PREFERRED_FORMATS
            [(format.max(0) as usize).min(PREFERRED_FORMATS.len() - 1)]
        .to_string(),
        default_quality: DEFAULT_QUALITIES
            [(quality.max(0) as usize).min(DEFAULT_QUALITIES.len() - 1)]
        .to_string(),
        audio_format: AUDIO_FORMATS[(audio_format.max(0) as usize).min(AUDIO_FORMATS.len() - 1)]
            .to_string(),
        audio_quality: AUDIO_QUALITIES
            [(audio_quality.max(0) as usize).min(AUDIO_QUALITIES.len() - 1)]
        .to_string(),
        subtitle_mode: SUBTITLE_OPTIONS
            [(subtitles.max(0) as usize).min(SUBTITLE_OPTIONS.len() - 1)]
        .to_string(),
        embed_metadata: metadata > 0,
        embed_thumbnail: thumbnail > 0,
        advanced_args: advanced_args.to_string(),
        shortcut_key,
        shortcut_modifiers,
        language: language_preference_value(language_preference).to_string(),
    };

    let path = match settings_file_path() {
        Ok(path) => path,
        Err(error) => {
            ui.set_settings_status(
                format!(
                    "{}: {error}",
                    localized(ui, "Ayarlar kaydedilemedi", "Could not save settings")
                )
                .into(),
            );
            return false;
        }
    };
    if let Some(parent) = path.parent() {
        if let Err(error) = fs::create_dir_all(parent) {
            ui.set_settings_status(
                format!(
                    "{}: {error}",
                    localized(
                        ui,
                        "Ayar klasörü oluşturulamadı",
                        "Could not create settings folder"
                    )
                )
                .into(),
            );
            return false;
        }
    }
    let serialized = match serde_json::to_vec_pretty(&settings) {
        Ok(serialized) => serialized,
        Err(error) => {
            ui.set_settings_status(
                format!(
                    "{}: {error}",
                    localized(ui, "Ayarlar kodlanamadı", "Could not serialize settings")
                )
                .into(),
            );
            return false;
        }
    };
    if let Err(error) = fs::write(&path, serialized) {
        ui.set_settings_status(
            format!(
                "{}: {error}",
                localized(ui, "Ayarlar kaydedilemedi", "Could not save settings")
            )
            .into(),
        );
        return false;
    }

    with_state(|s| s.settings = settings.clone());
    ui.set_language_preference_index(language_preference_index(&settings.language));
    ui.set_ui_language(resolve_language(&settings.language));
    ui.set_settings_status(localized(ui, "Ayarlar kaydedildi.", "Settings saved."));
    true
}

fn absolute_download_directory(directory: &str) -> Result<PathBuf, std::io::Error> {
    let path = PathBuf::from(directory);
    if path.is_absolute() {
        Ok(path)
    } else {
        std::env::current_dir().map(|current| current.join(path))
    }
}

fn format_index(format: &str) -> i32 {
    PREFERRED_FORMATS
        .iter()
        .position(|candidate| *candidate == format)
        .unwrap_or(0) as i32
}

fn quality_index(quality: &str) -> i32 {
    DEFAULT_QUALITIES
        .iter()
        .position(|candidate| *candidate == quality)
        .unwrap_or(0) as i32
}

fn migrate_default_quality(quality: &str) -> &str {
    if quality == "En yüksek mevcut" {
        "En iyi kalite"
    } else {
        quality
    }
}

fn audio_format_index(format: &str) -> i32 {
    AUDIO_FORMATS
        .iter()
        .position(|candidate| *candidate == format)
        .unwrap_or(0) as i32
}

fn audio_quality_index(quality: &str) -> i32 {
    AUDIO_QUALITIES
        .iter()
        .position(|candidate| *candidate == quality)
        .unwrap_or(0) as i32
}

fn subtitle_index(mode: &str) -> i32 {
    SUBTITLE_OPTIONS
        .iter()
        .position(|candidate| *candidate == mode)
        .unwrap_or(0) as i32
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

fn parse_advanced_args(text: &str) -> Result<Vec<String>, String> {
    const RESERVED: &[&str] = &[
        "--",
        "-J",
        "-j",
        "--dump-json",
        "--dump-single-json",
        "--get-url",
        "--get-title",
        "--get-id",
        "--get-filename",
        "--get-duration",
        "--get-thumbnail",
        "--list-formats",
        "-F",
        "--list-thumbnails",
        "--print",
        "--print-to-file",
        "-o",
        "--output",
        "-P",
        "--paths",
        "--progress",
        "--progress-template",
        "--newline",
        "--no-progress",
        "--no-playlist",
        "--yes-playlist",
    ];

    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let option = line.split('=').next().unwrap_or(line);
            let is_reserved = RESERVED.contains(&option)
                || line.starts_with("-o") && !line.starts_with("--")
                || line.starts_with("-P") && !line.starts_with("--");
            if is_reserved {
                Err(format!("{line} uygulama tarafından yönetiliyor"))
            } else {
                Ok(line.to_string())
            }
        })
        .collect()
}

fn configured_ytdlp(base: &YtDlp) -> Result<YtDlp, String> {
    let settings = with_state(|s| s.settings.clone());
    let mut args = parse_advanced_args(&settings.advanced_args)?;

    match settings.subtitle_mode.as_str() {
        "Ayrı dosya" => args.extend([
            "--write-subs".into(),
            "--write-auto-subs".into(),
            "--sub-langs".into(),
            "all".into(),
        ]),
        "Videoya göm" => args.extend([
            "--write-subs".into(),
            "--write-auto-subs".into(),
            "--sub-langs".into(),
            "all".into(),
            "--embed-subs".into(),
        ]),
        _ => {}
    }
    if settings.embed_metadata {
        args.push("--embed-metadata".into());
    }
    if settings.embed_thumbnail {
        args.push("--embed-thumbnail".into());
    }

    let mut configured = resolve_ytdlp(base);
    configured.extra_args = args;
    Ok(configured)
}

fn apply_preferred_format(option: &mut QualityOption, format: &str) {
    let Some(index) = option
        .args
        .iter()
        .position(|argument| argument == "--merge-output-format")
    else {
        return;
    };
    if let Some(container) = option.args.get_mut(index + 1) {
        *container = format.to_ascii_lowercase();
    }
    if option.label.contains("(otomatik)") {
        option.label = format!("En iyi kalite ({format})");
    } else if option.label.contains("(mp4)") {
        option.label = option.label.replace("(mp4)", &format!("({format})"));
    }
}

fn apply_audio_preferences(option: &mut QualityOption, format: &str, quality: &str) {
    let Some(format_index) = option
        .args
        .iter()
        .position(|argument| argument == "--audio-format")
    else {
        return;
    };
    if let Some(value) = option.args.get_mut(format_index + 1) {
        *value = format.to_ascii_lowercase();
    }
    if let Some(quality_index) = option
        .args
        .iter()
        .position(|argument| argument == "--audio-quality")
    {
        if let Some(value) = option.args.get_mut(quality_index + 1) {
            *value = quality.to_string();
        }
    }
    if let Some((_, current_format)) = option.label.rsplit_once('(') {
        let current_format = current_format.trim_end_matches(')');
        option.label = option
            .label
            .replace(current_format, &format.to_ascii_uppercase());
    }
}

fn default_option_index(options: &[QualityOption], preference: &str) -> usize {
    if preference == "Sadece ses" {
        return options
            .iter()
            .position(|option| option.label.starts_with("Sadece ses"))
            .unwrap_or(0);
    }

    let Some(target_height) = preference
        .split('p')
        .next()
        .and_then(|height| height.parse::<u32>().ok())
    else {
        return 0;
    };

    options
        .iter()
        .position(|option| {
            option
                .label
                .split('p')
                .next()
                .and_then(|height| height.parse::<u32>().ok())
                .is_some_and(|height| height <= target_height)
        })
        .or_else(|| {
            options.iter().rposition(|option| {
                option
                    .label
                    .split('p')
                    .next()
                    .and_then(|height| height.parse::<u32>().ok())
                    .is_some()
            })
        })
        .unwrap_or(0)
}

fn check_engine_updates(ui: &BarWindow, rt: &Handle, yt: &YtDlp) {
    if ui.get_mode() == BarMode::Loading || with_state(|s| has_active_downloads(&s.downloads)) {
        ui.set_settings_status(localized(
            ui,
            "Güncellemeden önce devam eden işleri bitirin.",
            "Finish active work before updating.",
        ));
        return;
    }
    if with_state(|s| {
        let already_running = s.engine_operation_in_progress;
        s.engine_operation_in_progress = true;
        already_running
    }) {
        ui.set_settings_status(localized(
            ui,
            "Güncelleme denetimi zaten sürüyor.",
            "An update check is already in progress.",
        ));
        return;
    }

    ui.set_settings_status(localized(
        ui,
        "yt-dlp güncellemesi denetleniyor...",
        "Checking for yt-dlp updates...",
    ));
    ui.set_engine_operation_in_progress(true);
    let english = ui.get_ui_language() == 1;
    let yt = resolve_ytdlp(yt);
    if find_tool_binary("yt-dlp").is_none() {
        with_state(|s| s.engine_operation_in_progress = false);
        ui.set_engine_operation_in_progress(false);
        ui.set_settings_status(localized(
            ui,
            "Önce yt-dlp'yi yükleyin.",
            "Install yt-dlp first.",
        ));
        return;
    }
    let weak = ui.as_weak();
    rt.spawn(async move {
        let yt_status = match yt.update().await {
            Ok(output) if output.is_empty() => {
                if english {
                    "yt-dlp: update check complete".to_string()
                } else {
                    "yt-dlp: güncelleme denetimi tamamlandı".to_string()
                }
            }
            Ok(output) => format!("yt-dlp: {}", short_output(&output)),
            Err(error) => format!("yt-dlp: {error}"),
        };
        let ffmpeg = find_tool_binary("ffmpeg").unwrap_or_else(|| PathBuf::from("ffmpeg"));
        let ffmpeg_status = match Command::new(ffmpeg)
            .arg("-version")
            .creation_flags(0x0800_0000)
            .output()
            .await
        {
            Ok(output) if output.status.success() => {
                let version = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .next()
                    .unwrap_or(if english {
                        "version unavailable"
                    } else {
                        "sürüm bilgisi yok"
                    })
                    .to_string();
                format!(
                    "ffmpeg: {version} ({})",
                    if english {
                        "updated externally"
                    } else {
                        "dışarıdan güncellenir"
                    }
                )
            }
            Ok(output) => {
                let message = String::from_utf8_lossy(&output.stderr);
                format!(
                    "{}: {}",
                    if english {
                        "Could not read ffmpeg version"
                    } else {
                        "ffmpeg sürümü okunamadı"
                    },
                    short_output(&message)
                )
            }
            Err(error) => format!(
                "{}: {error}",
                if english {
                    "ffmpeg could not be found or started"
                } else {
                    "ffmpeg bulunamadı veya çalıştırılamadı"
                }
            ),
        };
        let status = format!("{yt_status} · {ffmpeg_status}");
        if let Err(error) = weak.upgrade_in_event_loop(move |ui| {
            with_state(|s| s.engine_operation_in_progress = false);
            ui.set_engine_operation_in_progress(false);
            ui.set_settings_status(status.into());
        }) {
            eprintln!("Güncelleme sonucu arayüze aktarılamadı: {error}");
        }
    });
}

#[derive(Clone, Copy)]
enum InstallableEngine {
    YtDlp,
    Ffmpeg,
}

impl InstallableEngine {
    fn package_id(self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp.yt-dlp",
            Self::Ffmpeg => "Gyan.FFmpeg.Essentials",
        }
    }

    fn executable(self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp",
            Self::Ffmpeg => "ffmpeg",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp",
            Self::Ffmpeg => "FFmpeg",
        }
    }
}

fn install_engine(ui: &BarWindow, rt: &Handle, engine: InstallableEngine) {
    if ui.get_mode() == BarMode::Loading || with_state(|s| has_active_downloads(&s.downloads)) {
        ui.set_settings_status(localized(
            ui,
            "Yüklemeden önce devam eden işleri bitirin.",
            "Finish active work before installing an engine.",
        ));
        return;
    }
    if with_state(|s| {
        let already_running = s.engine_operation_in_progress;
        s.engine_operation_in_progress = true;
        already_running
    }) {
        ui.set_settings_status(localized(
            ui,
            "Başka bir motor işlemi zaten sürüyor.",
            "Another engine operation is already in progress.",
        ));
        return;
    }

    ui.set_engine_operation_in_progress(true);
    ui.set_settings_status(
        format!(
            "{} {}",
            if ui.get_ui_language() == 1 {
                "Installing"
            } else {
                "Yükleniyor:"
            },
            engine.label()
        )
        .into(),
    );
    let english = ui.get_ui_language() == 1;
    let weak = ui.as_weak();
    rt.spawn(async move {
        let mut arguments = vec![
                "install",
                "--id",
                engine.package_id(),
                "--exact",
                "--source",
                "winget",
                "--accept-source-agreements",
                "--accept-package-agreements",
                "--silent",
            ];
        if matches!(engine, InstallableEngine::YtDlp) {
            arguments.push("--ignore-dependencies");
        }
        let install_result = Command::new("winget")
            .args(arguments)
            .creation_flags(0x0800_0000)
            .output()
            .await;

        let result = match install_result {
            Ok(output) if output.status.success() => {
                if find_tool_binary(engine.executable()).is_some() {
                    Ok(())
                } else {
                    Err(format!(
                        "{} was installed, but its executable could not be located. Restart DLBar and check again.",
                        engine.label()
                    ))
                }
            }
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                let details = short_output(&format!("{stdout}\n{stderr}"));
                Err(if details.is_empty() {
                    format!(
                        "winget failed to install {} (exit code {}).",
                        engine.label(),
                        output.status
                    )
                } else {
                    format!("winget failed to install {}: {details}", engine.label())
                })
            }
            Err(error) => Err(format!(
                "Could not start winget to install {}: {error}",
                engine.label()
            )),
        };
        if let Err(error) = &result {
            eprintln!("{error}");
        }

        let ytdlp_installed = find_tool_binary("yt-dlp").is_some();
        let ffmpeg_installed = find_tool_binary("ffmpeg").is_some();
        let status = match result {
            Ok(()) if english => format!("{} installed successfully.", engine.label()),
            Ok(()) => format!("{} başarıyla yüklendi.", engine.label()),
            Err(error) => error,
        };
        if let Err(error) = weak.upgrade_in_event_loop(move |ui| {
            with_state(|s| s.engine_operation_in_progress = false);
            ui.set_engine_operation_in_progress(false);
            ui.set_yt_dlp_installed(ytdlp_installed);
            ui.set_ffmpeg_installed(ffmpeg_installed);
            ui.set_settings_status(status.into());
        }) {
            eprintln!("Motor kurulum sonucu arayüze aktarılamadı: {error}");
        }
    });
}

fn resolve_ytdlp(base: &YtDlp) -> YtDlp {
    let mut resolved = base.clone();
    if let Some(path) = find_tool_binary("yt-dlp") {
        resolved.bin = path;
    }
    resolved.ffmpeg = find_tool_binary("ffmpeg");
    resolved
}

fn find_tool_binary(name: &str) -> Option<PathBuf> {
    let executable = format!("{name}.exe");
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let mut search_directories = Vec::new();

    if let Some(local_app_data) = &local_app_data {
        search_directories.push(local_app_data.join("DLBar").join("bin"));
        search_directories.push(
            local_app_data
                .join("Microsoft")
                .join("WinGet")
                .join("Links"),
        );
    }
    if let Some(program_files) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
        search_directories.push(program_files.join("WinGet").join("Links"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        search_directories.extend(std::env::split_paths(&path));
    }

    for directory in search_directories {
        let candidate = directory.join(&executable);
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    let package_prefix = match name {
        "yt-dlp" => "yt-dlp.yt-dlp_",
        "ffmpeg" => "gyan.ffmpeg.essentials_",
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
    if let Some(program_files) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
        package_directories.push(program_files.join("WinGet").join("Packages"));
    }
    for packages in package_directories {
        if let Ok(packages) = fs::read_dir(packages) {
            for package in packages.filter_map(Result::ok) {
                let name = package.file_name().to_string_lossy().to_ascii_lowercase();
                if name.starts_with(package_prefix) {
                    if let Some(path) = find_named_executable(&package.path(), &executable, 5) {
                        return Some(path);
                    }
                }
            }
        }
    }
    None
}

fn find_named_executable(root: &Path, executable: &str, depth: usize) -> Option<PathBuf> {
    let candidate = root.join(executable);
    if candidate.is_file() {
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

fn short_output(output: &str) -> String {
    let mut compact = output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    if compact.chars().count() > 140 {
        compact = compact.chars().take(140).collect();
        compact.push('…');
    }
    compact
}

fn selected_format(option: &QualityOption) -> String {
    option
        .args
        .windows(2)
        .find_map(|args| {
            matches!(args[0].as_str(), "--audio-format" | "--merge-output-format")
                .then(|| args[1].to_uppercase())
        })
        .unwrap_or_else(|| "Otomatik".to_string())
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
            std::env::temp_dir().join(format!("dlbar-tool-lookup-{}-{unique}", std::process::id()));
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
