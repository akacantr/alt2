#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_update;
mod dependencies;
mod diagnostics;
mod downloads;
mod engine;
mod hotkey;
mod media_options;
mod settings;
mod shell;
mod startup;
mod thumbnail;
mod winutil;
use downloads::*;
use engine::*;
use media_options::*;
use settings::*;
use shell::*;
use thumbnail::*;

use alt2_core::{
    classify, cleanup_direct_download, cleanup_ytdlp_job, download_direct_controlled_limited,
    probe_direct, quality_options, wait_until_running, DownloadCommand, DownloadControl,
    DownloadJob, LinkKind, MediaInfo, Progress, QualityOption, SpotifyKind, YtDlp, YtDlpError,
};
use serde::{Deserialize, Serialize};
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};
use std::cell::RefCell;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::runtime::Handle;
use tokio::task::JoinSet;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListEx, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS,
    BROWSEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, SetForegroundWindow,
};

slint::include_modules!();

const WINDOW_TITLE: &str = "alt2Window";
const BAR_WIDTH: f32 = 680.0;
const BOTTOM_MARGIN: f32 = 16.0;
const FOCUS_GRACE: Duration = Duration::from_millis(600);
const FOCUS_POLL: Duration = Duration::from_millis(120);
const MAX_THUMBNAIL_BYTES: usize = 5 * 1024 * 1024;
const MAX_THUMBNAIL_DIMENSION: u32 = 4096;
const MAX_MEDIA_ENTRIES: usize = 30;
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
const INSTANCE_MUTEX_NAME: &str = "Local\\alt2.6C8F3F4A-QUICKBAR";

fn choose_download_directory(english: bool) -> Option<String> {
    let title = if english {
        "Choose the folder where Alt2 saves downloads"
    } else {
        "Alt2 indirmelerinin kaydedileceği klasörü seçin"
    };
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let owner_title: Vec<u16> = WINDOW_TITLE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut owner = unsafe { FindWindowW(std::ptr::null(), owner_title.as_ptr()) };
    if owner.is_null() {
        owner = unsafe { GetForegroundWindow() };
    } else {
        unsafe {
            SetForegroundWindow(owner);
        }
    }
    let mut display_name = [0u16; 260];
    let info = BROWSEINFOW {
        hwndOwner: owner,
        pidlRoot: std::ptr::null_mut(),
        pszDisplayName: display_name.as_mut_ptr(),
        lpszTitle: title.as_ptr(),
        ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
        lpfn: None,
        lParam: 0,
        iImage: 0,
    };
    let item = unsafe { SHBrowseForFolderW(&info) };
    if item.is_null() {
        return None;
    }
    let mut path = vec![0u16; 32_768];
    let resolved =
        unsafe { SHGetPathFromIDListEx(item, path.as_mut_ptr(), path.len() as u32, 0) != 0 };
    unsafe { CoTaskMemFree(item.cast()) };
    if !resolved {
        return None;
    }
    let end = path
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(path.len());
    Some(String::from_utf16_lossy(&path[..end]))
}

struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn acquire_single_instance() -> std::io::Result<Option<SingleInstanceGuard>> {
    #[cfg(debug_assertions)]
    let mutex_name = std::env::var("ALT2_TEST_INSTANCE_MUTEX")
        .unwrap_or_else(|_| INSTANCE_MUTEX_NAME.to_string());
    #[cfg(not(debug_assertions))]
    let mutex_name = INSTANCE_MUTEX_NAME.to_string();
    acquire_named_mutex(&mutex_name)
}

fn acquire_named_mutex(mutex_name: &str) -> std::io::Result<Option<SingleInstanceGuard>> {
    let name: Vec<u16> = mutex_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    if unsafe { GetLastError() } == 183 {
        unsafe {
            CloseHandle(handle);
        }
        return Ok(None);
    }
    Ok(Some(SingleInstanceGuard(handle)))
}

#[derive(Default)]
struct AppState {
    probe_generation: u64,
    url: String,
    title: String,
    options: Vec<QualityOption>,
    option_targets: Vec<Option<OptionTarget>>,
    is_playlist: bool,
    playlist_count: usize,
    current_thumbnail: Option<String>,
    downloads: Vec<DownloadEntry>,
    visible_download_ids: Vec<u64>,
    next_download_id: u64,
    settings: AppSettings,
    engine_operation_in_progress: bool,
    app_update_status: String,
    app_update_in_progress: bool,
    startup_registration_error: Option<String>,
}

struct DownloadLimiter {
    active: std::sync::atomic::AtomicUsize,
    maximum: std::sync::atomic::AtomicUsize,
}

impl DownloadLimiter {
    fn new(maximum: usize) -> Self {
        Self {
            active: std::sync::atomic::AtomicUsize::new(0),
            maximum: std::sync::atomic::AtomicUsize::new(maximum.clamp(1, 32)),
        }
    }

    fn set_maximum(&self, maximum: usize) {
        self.maximum.store(maximum.clamp(1, 32), Ordering::Release);
    }
}

struct DownloadPermit(Arc<DownloadLimiter>);

impl Drop for DownloadPermit {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone)]
struct OptionTarget {
    url: String,
    title: String,
    thumbnail: Option<String>,
    is_playlist: bool,
    playlist_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PlaylistDownloadManifest {
    version: u32,
    source_url: String,
    #[serde(default)]
    created_at_unix_100ns: u64,
    entries: Vec<alt2_core::PlaylistEntry>,
    completed_indices: std::collections::HashSet<usize>,
}

struct PlaylistDownloadContext<'a> {
    id: u64,
    source_url: &'a str,
    output_dir: &'a Path,
    option: &'a QualityOption,
    yt: &'a YtDlp,
    parent_control: &'a tokio::sync::watch::Receiver<DownloadCommand>,
    slots: &'a Arc<DownloadLimiter>,
    weak: &'a slint::Weak<BarWindow>,
    english: bool,
}

thread_local! {
    static STATE: RefCell<AppState> = RefCell::new(AppState::default());
    static FOCUS_TIMER: slint::Timer = slint::Timer::default();
}

fn with_state<R>(f: impl FnOnce(&mut AppState) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Cold-start Clipboard History is judged against process launch time, not
    // the later moment when the user opens the bar or the WinRT query returns.
    let process_started_at_windows_100ns = current_windows_time_100ns();
    // Keep one tray icon and one global shortcut listener per interactive
    // user session. A second launch exits quietly; the existing instance
    // remains responsible for opening the Quick Bar via its shortcut.
    let Some(_instance_guard) = acquire_single_instance()? else {
        return Ok(());
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let handle = rt.handle().clone();
    let yt = YtDlp::default();
    let ui = BarWindow::new()?;
    let tray = DownloadTray::new()?;
    let settings = load_settings();
    let startup_registration_error = startup::sync_registration(settings.launch_at_startup)
        .err()
        .map(|error| {
            crate::diagnostic_log!("Windows başlangıç kaydı eşitlenemedi: {error}");
            error.to_string()
        });
    let download_slots = Arc::new(DownloadLimiter::new(settings.download_concurrency));
    let active_language = resolve_language(&settings.language);
    let active_shortcut = Arc::new(AtomicU32::new(
        shortcut_code(&settings.shortcut_key, settings.shortcut_modifiers)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?,
    ));
    let (download_history, next_download_id) = load_download_history();
    with_state(|s| {
        s.settings = settings.clone();
        s.startup_registration_error = startup_registration_error;
        s.downloads = download_history;
        s.next_download_id = next_download_id;
        persist_download_history(&s.downloads);
    });
    ui.set_ui_language(active_language);
    ui.set_language_preference_index(language_preference_index(&settings.language));
    ui.set_download_concurrency_index((settings.download_concurrency as i32 - 1).clamp(0, 4));
    ui.set_download_concurrency_text(settings.download_concurrency.to_string().into());
    ui.set_speed_limit_text(settings.speed_limit_kib.to_string().into());
    ui.set_sound_success_index(i32::from(settings.sound_success));
    ui.set_sound_failure_index(i32::from(settings.sound_failure));
    ui.set_theme_index(i32::from(settings.theme == "light"));
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    ui.set_launch_at_startup(settings.launch_at_startup);
    ui.set_check_updates_on_startup(settings.check_updates_on_startup);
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
            pause_all_downloads();
            if let Some(ui) = weak.upgrade() {
                hide_bar(&ui);
            }
            // Give HTTP tasks time to flush/sync partial files and yt-dlp tasks
            // time to terminate their child process before the Tokio runtime is
            // dropped by main().
            slint::Timer::single_shot(Duration::from_millis(500), move || {
                if let Err(error) = slint::quit_event_loop() {
                    crate::diagnostic_log!("Uygulama kapatılamadı: {error}");
                }
            });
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

    ui.on_download_copy_url({
        let weak = ui.as_weak();
        move |index| {
            if let Some(ui) = weak.upgrade() {
                copy_download_url(&ui, index.max(0) as usize);
            }
        }
    });

    ui.on_download_open_file({
        let weak = ui.as_weak();
        move |index| {
            if let Some(ui) = weak.upgrade() {
                open_completed_download(&ui, index.max(0) as usize);
            }
        }
    });

    ui.on_history_filter_changed({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                refresh_downloads(&ui);
            }
        }
    });

    ui.on_download_action({
        let weak = ui.as_weak();
        let handle = handle.clone();
        let yt = yt.clone();
        let slots = Arc::clone(&download_slots);
        move |index| {
            if let Some(ui) = weak.upgrade() {
                let id = with_state(|s| s.visible_download_ids.get(index.max(0) as usize).copied());
                if let Some(id) = id {
                    resume_or_pause_download(&ui, id, &handle, &yt, &slots);
                }
            }
        }
    });

    ui.on_download_cancel({
        let weak = ui.as_weak();
        move |index| {
            if let Some(ui) = weak.upgrade() {
                let id = with_state(|s| s.visible_download_ids.get(index.max(0) as usize).copied());
                if let Some(id) = id {
                    cancel_download(&ui, id);
                }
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

    ui.on_choose_download_directory({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                if let Some(path) = choose_download_directory(ui.get_ui_language() == 1) {
                    ui.set_download_directory(path.into());
                }
            }
        }
    });

    ui.on_settings_saved({
        let weak = ui.as_weak();
        let active_shortcut = Arc::clone(&active_shortcut);
        let download_slots = Arc::clone(&download_slots);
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
              language_preference,
              _download_concurrency,
              _speed_limit,
              sound_success,
              sound_failure,
              theme,
              launch_at_startup,
              check_updates_on_startup,
              download_concurrency_text,
              speed_limit_text| {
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
                        download_concurrency: download_concurrency_text
                            .parse::<i32>()
                            .unwrap_or(-1),
                        speed_limit: speed_limit_text.parse::<i32>().unwrap_or(-1),
                        sound_success,
                        sound_failure,
                        theme,
                        launch_at_startup,
                        check_updates_on_startup,
                    },
                ) {
                    download_slots.set_maximum(with_state(|s| s.settings.download_concurrency));
                    if let Ok(code) = shortcut_code(shortcut_key.as_str(), shortcut_modifiers as u8)
                    {
                        active_shortcut.store(code, Ordering::Relaxed);
                    }
                    if let Some(tray) = tray_weak.upgrade() {
                        tray.set_ui_language(resolve_language(&with_state(|s| {
                            s.settings.language.clone()
                        })));
                    }
                    place_window(&ui, ui.get_bar_height());
                }
            }
        }
    });

    ui.on_shortcut_captured({
        let weak = ui.as_weak();
        move |key, modifiers| {
            if let Some(ui) = weak.upgrade() {
                match normalize_shortcut_key(key.as_str()) {
                    Some(key) if modifiers >= 0 => {
                        let modifiers = modifiers as u8
                            | if ui.get_picker_double() {
                                hotkey::MOD_DOUBLE_TAP
                            } else {
                                0
                            };
                        if let Err(error) = shortcut_code(&key, modifiers) {
                            ui.set_shortcut_status(
                                format!(
                                    "{}: {error}",
                                    localized(&ui, "Kısayol geçersiz", "Invalid shortcut")
                                )
                                .into(),
                            );
                            return;
                        }
                        ui.set_shortcut_key(key.clone().into());
                        ui.set_shortcut_modifiers(modifiers as i32);
                        ui.set_picker_key(key.clone().into());
                        ui.set_picker_control(modifiers & hotkey::MOD_CONTROL != 0);
                        ui.set_picker_alt(modifiers & hotkey::MOD_ALT != 0);
                        ui.set_picker_shift(modifiers & hotkey::MOD_SHIFT != 0);
                        ui.set_picker_win(modifiers & hotkey::MOD_WIN != 0);
                        ui.set_picker_modifiers(modifiers as i32);
                        ui.set_shortcut_label(
                            shortcut_label_for(&key, modifiers, ui.get_ui_language()).into(),
                        );
                        ui.set_shortcut_status(localized(
                            &ui,
                            "Kısayol seçildi; kaydetmeyi unutmayın.",
                            "Shortcut selected; remember to save.",
                        ));
                    }
                    _ => ui.set_shortcut_status(
                        format!(
                            "{}: {}",
                            localized(
                                &ui,
                                "Bu tuş desteklenmiyor; mevcut kısayol korundu",
                                "This key is unsupported; the current shortcut was kept"
                            ),
                            key
                        )
                        .into(),
                    ),
                }
            }
        }
    });

    ui.on_shortcut_picker_confirmed({
        let weak = ui.as_weak();
        move |selected_key, selected_modifiers| {
            let Some(ui) = weak.upgrade() else {
                return false;
            };
            let selected_modifiers = selected_modifiers.clamp(0, 31) as u8;
            let (key, modifiers) = if selected_key == "DoubleAlt" {
                if selected_modifiers == hotkey::MOD_DOUBLE_TAP {
                    ("DoubleAlt".to_string(), 0)
                } else {
                    ("LeftAlt".to_string(), selected_modifiers)
                }
            } else {
                (selected_key.to_string(), selected_modifiers)
            };

            match shortcut_code(&key, modifiers) {
                Ok(_) => {
                    ui.set_shortcut_key(key.clone().into());
                    ui.set_shortcut_modifiers(modifiers as i32);
                    ui.set_shortcut_label(
                        shortcut_label_for(&key, modifiers, ui.get_ui_language()).into(),
                    );
                    ui.set_shortcut_status(localized(
                        &ui,
                        "Kısayol seçildi; kaydetmeyi unutmayın.",
                        "Shortcut selected; remember to save.",
                    ));
                    true
                }
                Err(error) => {
                    ui.set_shortcut_status(
                        format!(
                            "{}: {error}",
                            localized(&ui, "Kısayol geçersiz", "Invalid shortcut")
                        )
                        .into(),
                    );
                    false
                }
            }
        }
    });

    ui.on_settings_closed({
        let weak = ui.as_weak();
        let active_shortcut = Arc::clone(&active_shortcut);
        move || {
            if let Some(ui) = weak.upgrade() {
                // Closing Settings without Save is a transaction cancel:
                // restore the last persisted preferences and shortcut.
                let restored = load_settings();
                let shortcut = shortcut_code(&restored.shortcut_key, restored.shortcut_modifiers)
                    .unwrap_or(hotkey::DOUBLE_ALT);
                active_shortcut.store(shortcut, Ordering::Release);
                with_state(|s| s.settings = restored);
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

    ui.on_update_available_engines({
        let weak = ui.as_weak();
        let handle = handle.clone();
        let yt = yt.clone();
        move |package_ids| {
            if let Some(ui) = weak.upgrade() {
                update_available_engines(&ui, &handle, &yt, &package_ids);
            }
        }
    });

    ui.on_check_app_updates({
        let weak = ui.as_weak();
        let handle = handle.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                app_update::check_for_app_update(&ui, &handle);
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

    ui.on_install_deno({
        let weak = ui.as_weak();
        let handle = handle.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                install_engine(&ui, &handle, InstallableEngine::Deno);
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

    let clipboard_capture = Arc::new(std::sync::Mutex::new(None::<(String, Instant)>));
    let monitor_stop = Arc::new(AtomicBool::new(false));
    let shortcut_clipboard_capture = Arc::clone(&clipboard_capture);
    let weak = ui.as_weak();
    let clipboard_handle = handle.clone();
    let clipboard_yt = yt.clone();
    let shortcut_monitor = hotkey::spawn_shortcut_monitor(
        Arc::clone(&active_shortcut),
        Arc::clone(&monitor_stop),
        move || {
            let clipboard_capture = Arc::clone(&shortcut_clipboard_capture);
            let handle = clipboard_handle.clone();
            let yt = clipboard_yt.clone();
            if let Err(error) = weak.upgrade_in_event_loop(move |ui| {
                toggle_bar(
                    &ui,
                    &clipboard_capture,
                    &handle,
                    &yt,
                    process_started_at_windows_100ns,
                )
            }) {
                crate::diagnostic_log!("Çift Alt kısayolu arayüzü güncelleyemedi: {error}");
            }
        },
    )?;
    let clipboard_monitor =
        spawn_clipboard_capture_monitor(Arc::clone(&clipboard_capture), Arc::clone(&monitor_stop));

    if settings.check_updates_on_startup {
        app_update::check_for_app_update(&ui, &handle);
    }

    #[cfg(debug_assertions)]
    if std::env::var_os("ALT2_TEST_SHOW_SETTINGS").is_some() {
        show_settings(&ui);
    }

    let event_loop_result = slint::run_event_loop_until_quit();
    monitor_stop.store(true, Ordering::Release);
    if shortcut_monitor.join().is_err() {
        crate::diagnostic_log!("Global kısayol izleyicisi düzgün sonlanmadı.");
    }
    if let Some(clipboard_monitor) = clipboard_monitor {
        if clipboard_monitor.join().is_err() {
            crate::diagnostic_log!("Pano izleyicisi düzgün sonlanmadı.");
        }
    }
    drop(rt);
    event_loop_result?;
    Ok(())
}

fn toggle_bar(
    ui: &BarWindow,
    clipboard_capture: &Arc<std::sync::Mutex<Option<(String, Instant)>>>,
    rt: &Handle,
    yt: &YtDlp,
    process_started_at_windows_100ns: i128,
) {
    if with_state(|s| has_active_downloads(&s.downloads)) {
        if !ui.window().is_visible() {
            open_bar(
                ui,
                clipboard_capture,
                rt,
                yt,
                process_started_at_windows_100ns,
            );
            return;
        }
        if ui.get_history_mode() || ui.get_compact() {
            expand_bar(ui);
        }
        if !winutil::is_foreground(WINDOW_TITLE) && !winutil::force_foreground(WINDOW_TITLE) {
            crate::diagnostic_log!("İndirme arayüzü öne alınamadı.");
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
        open_bar(
            ui,
            clipboard_capture,
            rt,
            yt,
            process_started_at_windows_100ns,
        );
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
        crate::diagnostic_log!("İndirme geçmişi penceresi öne alınamadı.");
    }
    ui.set_shown(true);
    watch_focus(ui);
}

fn show_settings(ui: &BarWindow) {
    show_download_history(ui);
    let settings = with_state(|s| s.settings.clone());
    ui.set_settings_mode(true);
    ui.set_shortcut_recording(false);
    let yt_dlp_installed = find_tool_binary("yt-dlp").is_some();
    let ffmpeg_installed = find_tool_binary("ffmpeg").is_some();
    let deno_installed = find_tool_binary("deno").is_some();
    let node_installed = find_tool_binary_on_path("node").is_some();
    let js_runtime_installed = deno_installed || node_installed;
    let engine_operation_in_progress = with_state(|s| s.engine_operation_in_progress);
    ui.set_yt_dlp_installed(yt_dlp_installed);
    ui.set_ffmpeg_installed(ffmpeg_installed);
    ui.set_js_runtime_installed(js_runtime_installed);
    ui.set_deno_installed(deno_installed);
    ui.set_node_installed(node_installed);
    ui.set_engine_operation_in_progress(engine_operation_in_progress);
    ui.set_available_engine_updates(SharedString::default());
    ui.set_yt_dlp_update_available(false);
    ui.set_ffmpeg_update_available(false);
    ui.set_deno_update_available(false);
    ui.set_node_update_available(false);
    let (app_update_status, app_update_in_progress) =
        with_state(|s| (s.app_update_status.clone(), s.app_update_in_progress));
    ui.set_app_update_status(app_update_status.into());
    ui.set_app_update_checking(app_update_in_progress);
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
    ui.set_download_concurrency_index((settings.download_concurrency as i32 - 1).clamp(0, 4));
    ui.set_download_concurrency_text(settings.download_concurrency.to_string().into());
    ui.set_speed_limit_text(settings.speed_limit_kib.to_string().into());
    ui.set_sound_success_index(i32::from(settings.sound_success));
    ui.set_sound_failure_index(i32::from(settings.sound_failure));
    ui.set_theme_index(i32::from(settings.theme == "light"));
    ui.set_settings_status(localized(
        ui,
        "Gerekli araçları bu bölümden kontrol edin veya güncelleyin.",
        "Check or update the required tools in this section.",
    ));
    if let Some(error) = with_state(|s| s.startup_registration_error.clone()) {
        ui.set_settings_status(
            format!(
                "{}: {error}",
                localized(
                    ui,
                    "Windows başlangıç kaydı güncellenemedi",
                    "Could not update the Windows startup entry"
                )
            )
            .into(),
        );
    }
    ui.set_launch_at_startup(settings.launch_at_startup);
    ui.set_check_updates_on_startup(settings.check_updates_on_startup);
    place_window(ui, ui.get_bar_height());
}

fn expand_bar(ui: &BarWindow) {
    with_state(|s| {
        s.probe_generation += 1;
        s.options.clear();
    });
    ui.set_history_mode(false);
    ui.set_settings_mode(false);
    ui.set_shortcut_recording(false);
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

fn open_bar(
    ui: &BarWindow,
    clipboard_capture: &Arc<std::sync::Mutex<Option<(String, Instant)>>>,
    rt: &Handle,
    yt: &YtDlp,
    process_started_at_windows_100ns: i128,
) {
    ui.set_shown(false);
    ui.set_history_mode(false);
    ui.set_settings_mode(false);
    ui.set_compact(false);

    let mut link = String::new();
    let mut copied_at = None;
    if let Ok(mut cb) = arboard::Clipboard::new() {
        if let Ok(text) = cb.get_text() {
            if classify(&text).is_some() {
                link = text.trim().to_string();
                copied_at = clipboard_capture.lock().ok().and_then(|capture| {
                    capture.as_ref().and_then(|entry| {
                        clipboard_capture_matches_url(Some(entry), &link, Instant::now())
                            .then_some(entry.1)
                    })
                });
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
    ui.set_link(link.clone().into());
    refresh_downloads(ui);

    if ui.show().is_err() {
        return;
    }

    place_window(ui, ui.get_bar_height());
    winutil::force_foreground(WINDOW_TITLE);
    ui.invoke_focus_input();

    // A URL copied immediately before opening the quick bar is inspected
    // automatically. Older clipboard contents keep the established manual
    // workflow: the URL is filled into the input and Enter is still required.
    if clipboard_capture_is_recent(copied_at) {
        let link = link.clone();
        let weak = ui.as_weak();
        let rt = rt.clone();
        let yt = yt.clone();
        slint::Timer::single_shot(Duration::from_millis(24), move || {
            if let Some(ui) = weak.upgrade() {
                on_submit(&ui, &link, &rt, &yt);
            }
        });
    } else if !link.is_empty() {
        // When alt2 was not running at copy time, Windows clipboard history is
        // the only supported source that exposes the original copy timestamp.
        // Query only the current URL, only after the bar is foreground, and
        // never persist or enumerate unrelated clipboard contents.
        let history_link = link.clone();
        let submit_link = link.clone();
        let weak = ui.as_weak();
        let history = rt.spawn_blocking(move || {
            std::thread::sleep(Duration::from_millis(120));
            clipboard_history_contains_recent_url(&history_link, process_started_at_windows_100ns)
        });
        let handle = rt.clone();
        let yt = yt.clone();
        rt.spawn(async move {
            if !matches!(history.await, Ok(true)) {
                return;
            }
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if ui.get_link() == submit_link
                    && ui.window().is_visible()
                    && ui.get_mode() == BarMode::Input
                {
                    on_submit(&ui, &submit_link, &handle, &yt);
                }
            });
        });
    }

    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::from_millis(16), move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_shown(true);
            if !winutil::is_foreground(WINDOW_TITLE) && !winutil::force_foreground(WINDOW_TITLE) {
                crate::diagnostic_log!("Uygulama penceresi öne alınamadı.");
            }
            ui.invoke_focus_input();
            watch_focus(&ui);
        }
    });
}

fn clipboard_capture_is_recent(copied_at: Option<Instant>) -> bool {
    copied_at.is_some_and(|at| at.elapsed() <= Duration::from_secs(5))
}

fn clipboard_capture_matches_url(
    capture: Option<&(String, Instant)>,
    expected_url: &str,
    now: Instant,
) -> bool {
    capture.is_some_and(|(captured_url, captured_at)| {
        captured_url == expected_url
            && now
                .checked_duration_since(*captured_at)
                .is_some_and(|age| age <= Duration::from_secs(5))
    })
}

fn clipboard_history_timestamp_is_recent(now_100ns: i128, copied_at_100ns: i128) -> bool {
    copied_at_100ns <= now_100ns && now_100ns.saturating_sub(copied_at_100ns) <= 50_000_000
}

fn current_windows_time_100ns() -> i128 {
    const WINDOWS_EPOCH_OFFSET_100NS: i128 = 116_444_736_000_000_000;
    let unix_100ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        / 100;
    unix_100ns as i128 + WINDOWS_EPOCH_OFFSET_100NS
}

fn clipboard_history_entry_matches(
    expected_url: &str,
    entry_text: Option<&str>,
    now_100ns: i128,
    copied_at_100ns: i128,
) -> bool {
    clipboard_history_timestamp_is_recent(now_100ns, copied_at_100ns)
        && entry_text.is_some_and(|text| text.trim() == expected_url)
}

fn clipboard_history_items_contain_recent_url(
    expected_url: &str,
    history_available: bool,
    now_100ns: i128,
    entries: &[(Option<&str>, i128)],
) -> bool {
    history_available
        && entries.iter().any(|(text, copied_at)| {
            clipboard_history_entry_matches(expected_url, *text, now_100ns, *copied_at)
        })
}

#[cfg(windows)]
fn clipboard_history_contains_recent_url(
    expected_url: &str,
    reference_now_windows_100ns: i128,
) -> bool {
    use windows::ApplicationModel::DataTransfer::{Clipboard, StandardDataFormats};
    use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

    if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
        return false;
    }

    let result = (|| -> windows::core::Result<bool> {
        let history = Clipboard::GetHistoryItemsAsync()?.join()?;
        if history.Status()?.0 != 0 {
            return Ok(false);
        }
        let items = history.Items()?;
        let text_format = StandardDataFormats::Text()?;

        let mut entries = Vec::new();
        for index in 0..items.Size()? {
            let item = items.GetAt(index)?;
            let copied_at = item.Timestamp()?.UniversalTime as i128;
            // Clipboard History may contain unrelated older material. Avoid
            // requesting its text payload unless its timestamp can possibly
            // satisfy this cold-start's five-second window.
            if !clipboard_history_timestamp_is_recent(reference_now_windows_100ns, copied_at) {
                continue;
            }
            let content = item.Content()?;
            if !content.Contains(&text_format)? {
                continue;
            }
            let text = content.GetTextAsync()?.join()?.to_string();
            entries.push((text, copied_at));
        }
        let entries = entries
            .iter()
            .map(|(text, timestamp)| (Some(text.as_str()), *timestamp))
            .collect::<Vec<_>>();
        Ok(clipboard_history_items_contain_recent_url(
            expected_url,
            true,
            reference_now_windows_100ns,
            &entries,
        ))
    })();

    unsafe { RoUninitialize() };
    result.unwrap_or(false)
}

#[cfg(not(windows))]
fn clipboard_history_contains_recent_url(
    _expected_url: &str,
    _reference_now_windows_100ns: i128,
) -> bool {
    false
}

fn spawn_clipboard_capture_monitor(
    capture: Arc<std::sync::Mutex<Option<(String, Instant)>>>,
    stop: Arc<AtomicBool>,
) -> Option<std::thread::JoinHandle<()>> {
    let spawn = std::thread::Builder::new()
        .name("alt2-clipboard-capture".into())
        .spawn(move || {
            // Clipboard sequence numbers change even when the user copies the
            // exact same URL again, unlike comparing clipboard text alone.
            let mut previous_sequence =
                unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() };
            let mut clipboard = match arboard::Clipboard::new() {
                Ok(clipboard) => clipboard,
                Err(error) => {
                    crate::diagnostic_log!("Pano izleyicisi başlatılamadı: {error}");
                    return;
                }
            };
            while !stop.load(Ordering::Acquire) {
                let sequence = unsafe {
                    windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber()
                };
                if sequence != previous_sequence {
                    previous_sequence = sequence;
                    if let Ok(text) = clipboard.get_text() {
                        let text = text.trim();
                        if let Ok(mut current) = capture.lock() {
                            *current = if classify(text).is_some() {
                                Some((text.to_string(), Instant::now()))
                            } else {
                                None
                            };
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    match spawn {
        Ok(handle) => Some(handle),
        Err(error) => {
            crate::diagnostic_log!("Pano izleyicisi başlatılamadı: {error}");
            None
        }
    }
}

fn place_window(ui: &BarWindow, logical_height: f32) {
    let sf = ui.window().scale_factor();
    let (left, top, right, bottom) = winutil::work_area();
    let width = with_state(|s| match s.settings.layout_mode.as_str() {
        "compact" => 560.0,
        "wide" => 820.0,
        _ => BAR_WIDTH,
    })
    .min((((right - left) as f32 / sf) - 32.0).max(1.0));
    let w = (width * sf).round() as u32;
    let h = ((logical_height * sf).round() as u32).min((bottom - top - 32).max(1) as u32);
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
        Some(LinkKind::DirectFile) => prepare_direct_file(ui, text.to_string(), rt),
    }
}

fn prepare_direct_file(ui: &BarWindow, url: String, rt: &Handle) {
    let gen = with_state(|s| {
        s.probe_generation += 1;
        s.url = url.clone();
        s.probe_generation
    });
    ui.set_mode(BarMode::Loading);
    ui.set_status(localized(
        ui,
        "Dosya bilgileri alınıyor...",
        "Inspecting file details...",
    ));

    let weak = ui.as_weak();
    rt.spawn(async move {
        let result = probe_direct(&url).await;
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if with_state(|s| s.probe_generation) != gen {
                return;
            }
            match result {
                Ok(info) => {
                    let mut details = Vec::new();
                    if let Some(content_type) = &info.content_type {
                        details.push(content_type.clone());
                    }
                    if let Some(size) = info.size {
                        details.push(format_file_size(size));
                    }
                    details.push(if info.supports_resume {
                        localized(&ui, "Devam ettirme destekleniyor", "Resume supported")
                            .to_string()
                    } else {
                        localized(&ui, "Devam ettirme doğrulanamadı", "Resume not confirmed")
                            .to_string()
                    });
                    let title = info.filename.clone();
                    let label = format!(
                        "{} · {}",
                        localized(&ui, "Orijinal dosya", "Original file"),
                        details.join(" · ")
                    );
                    with_state(|s| {
                        s.title = title.clone();
                        s.options = vec![QualityOption {
                            label: label.clone(),
                            args: Vec::new(),
                        }];
                        s.option_targets = vec![None];
                        s.is_playlist = false;
                        s.playlist_count = 0;
                        s.current_thumbnail = None;
                    });
                    ui.set_options(ModelRc::new(VecModel::from(vec![label.into()])));
                    ui.set_selected(0);
                    ui.set_status(title.into());
                    ui.set_mode(BarMode::Options);
                }
                Err(error) => {
                    crate::diagnostic_log!("Doğrudan dosya bağlantısı incelenemedi: {error}");
                    ui.set_mode(BarMode::Input);
                    ui.set_status(
                        format!(
                            "{}: {}",
                            localized(&ui, "Dosya incelenemedi", "Could not inspect file"),
                            friendly_error(&error.to_string(), ui.get_ui_language())
                        )
                        .into(),
                    );
                }
            }
        });
    });
}

fn format_file_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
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
            crate::diagnostic_log!("Medya analizi başarısız: {raw}");
            ui.set_mode(BarMode::Input);
            ui.set_status(
                format!(
                    "{}: {}",
                    localized(ui, "Bağlantı analiz edilemedi", "Could not analyze link"),
                    friendly_error(&raw, ui.get_ui_language())
                )
                .into(),
            );
        }
        Ok(info) => {
            let is_playlist = info.is_playlist();
            let playlist_count = info.playlist_entry_count();
            if is_playlist && !info.entries.iter().any(|entry| !entry.is_null()) {
                ui.set_mode(BarMode::Input);
                ui.set_status(localized(
                    ui,
                    "Oynatma listesinde indirilebilir öğe bulunamadı.",
                    "The playlist contains no downloadable entries.",
                ));
                return;
            }
            let (preferred_format, default_quality, audio_format, audio_quality) =
                with_state(|s| {
                    (
                        s.settings.preferred_format.clone(),
                        s.settings.default_quality.clone(),
                        s.settings.audio_format.clone(),
                        s.settings.audio_quality.clone(),
                    )
                });
            let (opts, targets, media_count) = build_media_options(
                &info,
                &with_state(|s| s.url.clone()),
                &preferred_format,
                &audio_format,
                &audio_quality,
            );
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
            let source = info
                .channel
                .as_deref()
                .or(info.uploader.as_deref())
                .or(info.extractor.as_deref())
                .unwrap_or("unknown source");
            let status = match info.duration {
                Some(d) => format!("{title} · {source} · {}", fmt_duration(d)),
                None if media_count > 0 => {
                    if ui.get_ui_language() == 1 {
                        format!(
                            "{title} · {source} · {} of {} media items",
                            media_count,
                            playlist_count.max(media_count)
                        )
                    } else {
                        format!(
                            "{title} · {source} · {} / {} medya öğesi",
                            media_count,
                            playlist_count.max(media_count)
                        )
                    }
                }
                None if is_playlist => {
                    if ui.get_ui_language() == 1 {
                        format!("{title} · {source} · {playlist_count} videos")
                    } else {
                        format!("{title} · {source} · {playlist_count} video")
                    }
                }
                None => format!("{title} · {source}"),
            };
            let thumbnail = info.thumbnail.clone();
            with_state(|s| {
                s.options = opts;
                s.option_targets = targets;
                s.title = title;
                s.is_playlist = is_playlist;
                s.playlist_count = playlist_count;
                s.current_thumbnail = thumbnail;
            });
            ui.set_options(ModelRc::new(VecModel::from(labels)));
            ui.set_selected(selected as i32);
            ui.set_status(status.into());
            ui.set_mode(BarMode::Options);
        }
    }
}

fn build_media_options(
    info: &MediaInfo,
    root_url: &str,
    preferred_format: &str,
    audio_format: &str,
    audio_quality: &str,
) -> (Vec<QualityOption>, Vec<Option<OptionTarget>>, usize) {
    let mut options = Vec::new();
    let mut targets = Vec::new();
    let mut media_entries = Vec::new();

    for entry in info.entries.iter().take(MAX_MEDIA_ENTRIES) {
        let Ok(media) = serde_json::from_value::<MediaInfo>(entry.clone()) else {
            continue;
        };
        let entry_url = media
            .webpage_url
            .clone()
            .or_else(|| media.original_url.clone())
            .or_else(|| media.url.clone());
        let Some(entry_url) =
            entry_url.filter(|url| url.starts_with("https://") || url.starts_with("http://"))
        else {
            continue;
        };
        let entry_title = media
            .title
            .clone()
            .unwrap_or_else(|| format!("Medya {}", media_entries.len() + 1));
        media_entries.push((media, entry_url, entry_title));
    }

    if media_entries.is_empty() {
        options = quality_options(info);
        for option in &mut options {
            apply_preferred_format(option, preferred_format);
            apply_audio_preferences(option, audio_format, audio_quality);
        }
        targets.resize(options.len(), None);
    } else {
        // A page may expose several independent media items. Present each
        // item's real formats as a compact group in the same list.
        for (media, media_url, media_title) in &media_entries {
            let mut media_options = quality_options(media);
            for option in &mut media_options {
                apply_preferred_format(option, preferred_format);
                apply_audio_preferences(option, audio_format, audio_quality);
                option.label = format!("{} · {}", option.label, media_title);
                options.push(option.clone());
                targets.push(Some(OptionTarget {
                    url: media_url.clone(),
                    title: media_title.clone(),
                    thumbnail: media.thumbnail.clone(),
                    is_playlist: false,
                    playlist_count: 0,
                }));
            }
        }

        // Keep the existing playlist capability available as one explicit
        // choice, while allowing individual entries above.
        if info.is_playlist() {
            let mut aggregate = info.clone();
            aggregate.formats = media_entries
                .iter()
                .flat_map(|(media, _, _)| media.formats.clone())
                .collect();
            let mut playlist_options = quality_options(&aggregate);
            for option in &mut playlist_options {
                apply_preferred_format(option, preferred_format);
                apply_audio_preferences(option, audio_format, audio_quality);
                option.label = format!("Tüm liste · {}", option.label);
                options.push(option.clone());
                targets.push(Some(OptionTarget {
                    url: root_url.to_string(),
                    title: info
                        .title
                        .clone()
                        .unwrap_or_else(|| "Oynatma listesi".into()),
                    thumbnail: info.thumbnail.clone(),
                    is_playlist: true,
                    playlist_count: info.playlist_entry_count(),
                }));
            }
        }
    }

    (options, targets, media_entries.len())
}

fn start_download(
    ui: &BarWindow,
    index: usize,
    rt: &Handle,
    yt: &YtDlp,
    download_slots: &Arc<DownloadLimiter>,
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
            let target = s.option_targets.get(index).cloned().flatten();
            (
                target
                    .as_ref()
                    .map_or_else(|| s.url.clone(), |target| target.url.clone()),
                target
                    .as_ref()
                    .map_or_else(|| s.title.clone(), |target| target.title.clone()),
                o,
                target
                    .as_ref()
                    .and_then(|target| target.thumbnail.clone())
                    .or_else(|| s.current_thumbnail.clone()),
                target
                    .as_ref()
                    .map_or(s.is_playlist, |target| target.is_playlist),
                target
                    .as_ref()
                    .map_or(s.playlist_count, |target| target.playlist_count),
            )
        })
    });
    let Some((url, title, option, thumbnail_url, is_playlist, playlist_count)) = picked else {
        return;
    };
    let direct_file = classify(&url) == Some(LinkKind::DirectFile);
    let yt_config = if direct_file {
        yt.clone()
    } else {
        match configured_ytdlp(yt) {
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
        }
    };
    let quality = if is_playlist {
        format!("Playlist · {playlist_count} video · {}", option.label)
    } else {
        option.label.clone()
    };
    let format = selected_format(&option);
    let dir = with_state(|s| PathBuf::from(&s.settings.download_directory));
    let (control, control_rx) = DownloadControl::new();

    let id = with_state(|s| {
        let id = s.next_download_id;
        s.next_download_id += 1;
        s.downloads.push(DownloadEntry {
            id,
            title,
            quality,
            format,
            progress: 0.0,
            progress_detail: String::new(),
            speed: String::new(),
            eta: String::new(),
            state: DownloadState::Queued,
            hide_from_normal_view: false,
            file_path: None,
            abort_handle: None,
            thumbnail: None,
            source_url: url.clone(),
            option_args: option.args.clone(),
            output_dir: dir.clone(),
            direct_file,
            is_playlist,
            playlist_count,
            control: control.clone(),
            control_rx: control_rx.clone(),
            completed_playlist_index: 0,
            current_playlist_index: None,
            format_progress: std::collections::HashMap::new(),
            last_history_persist: Instant::now(),
        });
        persist_download_history(&s.downloads);
        id
    });
    ui.set_compact(true);
    refresh_downloads(ui);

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
                        crate::diagnostic_log!("Video küçük resmi arayüze aktarılamadı: {error}");
                    }
                }
                Err(error) => crate::diagnostic_log!("Video küçük resmi alınamadı: {error}"),
            }
        });
    }

    spawn_download_task(ui, id, rt, &yt_config, download_slots);
}

fn resume_or_pause_download(
    ui: &BarWindow,
    id: u64,
    rt: &Handle,
    yt: &YtDlp,
    slots: &Arc<DownloadLimiter>,
) {
    let active = with_state(|s| {
        s.downloads
            .iter()
            .find(|download| download.id == id)
            .is_some_and(|download| {
                matches!(
                    &download.state,
                    DownloadState::Queued | DownloadState::Downloading | DownloadState::Retrying
                )
            })
    });
    if active {
        pause_download(ui, id);
        return;
    }
    let action = with_state(|s| {
        let Some(download) = s.downloads.iter_mut().find(|download| download.id == id) else {
            return 0;
        };
        match &download.state {
            DownloadState::Paused
            | DownloadState::Failed(_)
            | DownloadState::Cancelled
            | DownloadState::Interrupted => {
                if matches!(
                    &download.state,
                    DownloadState::Cancelled | DownloadState::Interrupted
                ) {
                    let (new_control, new_receiver) = DownloadControl::new();
                    download.control = new_control;
                    download.control_rx = new_receiver;
                }
                download.control.command(DownloadCommand::Running);
                download.state = DownloadState::Queued;
                if !has_download_task(&download.abort_handle) {
                    2
                } else {
                    3
                }
            }
            DownloadState::Queued | DownloadState::Downloading | DownloadState::Retrying => 0,
            DownloadState::Completed => 4,
        }
    });
    with_state(|s| persist_download_history(&s.downloads));
    refresh_downloads(ui);
    if action == 2 {
        spawn_download_task(ui, id, rt, yt, slots);
    } else if action == 4 {
        redownload_download(ui, id, rt, yt, slots);
    }
}

fn redownload_download(
    ui: &BarWindow,
    source_id: u64,
    rt: &Handle,
    yt: &YtDlp,
    slots: &Arc<DownloadLimiter>,
) {
    let new_id = with_state(|s| {
        let source = s
            .downloads
            .iter()
            .find(|download| download.id == source_id)
            .map(|download| {
                (
                    download.title.clone(),
                    download.quality.clone(),
                    download.format.clone(),
                    download.source_url.clone(),
                    download.option_args.clone(),
                    download.output_dir.clone(),
                    download.direct_file,
                    download.is_playlist,
                    download.playlist_count,
                )
            })?;
        let (control, control_rx) = DownloadControl::new();
        let id = s.next_download_id;
        s.next_download_id = s.next_download_id.saturating_add(1).max(1);
        s.downloads.push(DownloadEntry {
            id,
            title: source.0,
            quality: source.1,
            format: source.2,
            progress: 0.0,
            progress_detail: String::new(),
            speed: String::new(),
            eta: String::new(),
            state: DownloadState::Queued,
            hide_from_normal_view: false,
            file_path: None,
            abort_handle: None,
            thumbnail: None,
            source_url: source.3,
            option_args: source.4,
            output_dir: source.5,
            direct_file: source.6,
            is_playlist: source.7,
            playlist_count: source.8,
            control,
            control_rx,
            completed_playlist_index: 0,
            current_playlist_index: None,
            format_progress: std::collections::HashMap::new(),
            last_history_persist: Instant::now(),
        });
        persist_download_history(&s.downloads);
        Some(id)
    });
    if let Some(id) = new_id {
        refresh_downloads(ui);
        spawn_download_task(ui, id, rt, yt, slots);
    }
}

fn spawn_download_task(
    ui: &BarWindow,
    id: u64,
    rt: &Handle,
    yt: &YtDlp,
    download_slots: &Arc<DownloadLimiter>,
) {
    let job = with_state(|s| {
        s.downloads
            .iter()
            .find(|download| download.id == id)
            .map(|download| {
                (
                    download.source_url.clone(),
                    download.title.clone(),
                    download.option_args.clone(),
                    download.output_dir.clone(),
                    download.direct_file,
                    download.is_playlist,
                    download.playlist_count,
                    download.control_rx.clone(),
                    s.settings.speed_limit_kib,
                )
            })
    });
    let Some((
        url,
        _title,
        option_args,
        dir,
        direct_file,
        is_playlist,
        playlist_count,
        mut control_rx,
        speed_limit_kib,
    )) = job
    else {
        return;
    };
    if with_state(|s| {
        s.downloads
            .iter()
            .find(|download| download.id == id)
            .is_some_and(|download| has_download_task(&download.abort_handle))
    }) {
        return;
    }
    let mut option = QualityOption {
        label: String::new(),
        args: option_args,
    };
    // Apply the configured yt-dlp rate cap to every yt-dlp job, including
    // independent playlist children. Direct HTTP jobs use their own limiter.
    if !direct_file {
        append_speed_limit_args(&mut option.args, speed_limit_kib);
    }
    let yt = resolve_ytdlp(yt);
    let weak = ui.as_weak();
    let english = ui.get_ui_language() == 1;
    let slots = Arc::clone(download_slots);
    let task = rt.spawn(async move {
        let mut retries = 0_u32;
        loop {
            if is_playlist {
                let _ = weak.upgrade_in_event_loop(move |ui| on_download_started(&ui, id));
                match download_playlist_independent(
                    PlaylistDownloadContext {
                        id,
                        source_url: &url,
                        output_dir: &dir,
                        option: &option,
                        yt: &yt,
                        parent_control: &control_rx,
                        slots: &slots,
                        weak: &weak,
                        english,
                    },
                )
                .await
                {
                    Ok(path) => {
                        let _ = weak.upgrade_in_event_loop(move |ui| on_download_done(&ui, id, Ok(path)));
                        return;
                    }
                    Err(YtDlpError::Paused) => {
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            with_state(|s| {
                                if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) {
                                    download.state = DownloadState::Paused;
                                }
                                persist_download_history(&s.downloads);
                            });
                            refresh_downloads(&ui);
                        });
                        match wait_until_running(&mut control_rx).await {
                            DownloadCommand::Running => continue,
                            DownloadCommand::Cancelled => {
                                let _ = weak.upgrade_in_event_loop(move |ui| {
                                    on_download_done(&ui, id, Err("İndirme iptal edildi".into()));
                                });
                                return;
                            }
                            DownloadCommand::Paused => continue,
                        }
                    }
                    Err(YtDlpError::Cancelled) => {
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            on_download_done(&ui, id, Err("İndirme iptal edildi".into()));
                        });
                        return;
                    }
                    Err(error) if error.is_retryable() && retries < 3 => {
                        retries += 1;
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            with_state(|s| {
                                if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) {
                                    download.state = DownloadState::Retrying;
                                }
                                persist_download_history(&s.downloads);
                            });
                            refresh_downloads(&ui);
                        });
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(500 * (1_u64 << retries))) => {},
                            changed = control_rx.changed() => { let _ = changed; }
                        }
                    }
                    Err(error) => {
                        let raw = error.to_string();
                        crate::diagnostic_log!("Playlist indirmesi başarısız: {raw}");
                        let message = friendly_error(&raw, if english { 1 } else { 0 });
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            on_download_done(&ui, id, Err(message));
                        });
                        return;
                    }
                }
                continue;
            }
            let permit = match acquire_download_slot(&slots, &mut control_rx).await {
                Ok(permit) => permit,
                Err(DownloadCommand::Cancelled) => {
                    if direct_file {
                        cleanup_direct_download(&dir, id).await;
                    } else {
                        cleanup_ytdlp_job(&dir, id).await;
                    }
                    let _ = weak.upgrade_in_event_loop(move |ui| on_download_done(&ui, id, Err("İndirme iptal edildi".into())));
                    return;
                }
                Err(DownloadCommand::Paused | DownloadCommand::Running) => continue,
            };
            if *control_rx.borrow() != DownloadCommand::Running { drop(permit); continue; }
            let _ = weak.upgrade_in_event_loop(move |ui| on_download_started(&ui, id));
            let progress_weak = weak.clone();
            let result: Result<PathBuf, (String, bool)> = if direct_file {
                download_direct_controlled_limited(&url, &dir, id, &mut control_rx, (speed_limit_kib > 0).then_some(speed_limit_kib), move |p: Progress| {
                    let _ = progress_weak.upgrade_in_event_loop(move |ui| on_progress(&ui, id, &p, 0));
                })
                .await
                // The direct downloader already owns its bounded HTTP retry
                // policy. Do not multiply those attempts at the queue layer.
                .map_err(|error| {
                    crate::diagnostic_log!("Doğrudan dosya indirmesi başarısız: {error}");
                    (
                        friendly_error(&error.to_string(), if english { 1 } else { 0 }),
                        false,
                    )
                })
            } else {
                yt.download_controlled(&url, &dir, &option, DownloadJob { id, is_playlist }, &mut control_rx, move |p: Progress| {
                    let _ = progress_weak.upgrade_in_event_loop(move |ui| on_progress(&ui, id, &p, playlist_count));
                }).await.map(|path| if is_playlist { dir.clone() } else { path }).map_err(|error| {
                    let retryable = error.is_retryable();
                    let raw = match &error { YtDlpError::Failed(message) => message.clone(), other => other.to_string() };
                    crate::diagnostic_log!("yt-dlp indirmesi başarısız: {raw}");
                    (friendly_error(&raw, if english { 1 } else { 0 }), retryable)
                })
            };
            drop(permit);
            match result {
                Ok(path) => {
                    let _ = weak.upgrade_in_event_loop(move |ui| on_download_done(&ui, id, Ok(path)));
                    return;
                }
                Err((message, _)) if matches!(*control_rx.borrow(), DownloadCommand::Paused) => {
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        with_state(|s| { if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) { download.state = DownloadState::Paused; } persist_download_history(&s.downloads); });
                        refresh_downloads(&ui);
                    });
                    let _ = message;
                }
                Err((message, _)) if matches!(*control_rx.borrow(), DownloadCommand::Cancelled) => {
                    let _ = weak.upgrade_in_event_loop(move |ui| on_download_done(&ui, id, Err(message)));
                    return;
                }
                Err((message, retryable)) if retryable && retries < 3 => {
                    retries += 1;
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        with_state(|s| { if let Some(download) = s.downloads.iter_mut().find(|d| d.id == id) { download.state = DownloadState::Retrying; } persist_download_history(&s.downloads); });
                        refresh_downloads(&ui);
                    });
                    tokio::select! { _ = tokio::time::sleep(Duration::from_millis(500 * (1_u64 << retries))) => {}, changed = control_rx.changed() => { let _ = changed; } }
                    let _ = message;
                }
                Err((message, _)) => {
                    let _ = weak.upgrade_in_event_loop(move |ui| on_download_done(&ui, id, Err(message)));
                    return;
                }
            }
        }
    });
    with_state(|s| {
        if let Some(download) = s.downloads.iter_mut().find(|download| download.id == id) {
            download.abort_handle = Some(task.abort_handle());
        }
    });
}

fn has_download_task(abort_handle: &Option<tokio::task::AbortHandle>) -> bool {
    abort_handle.is_some()
}

async fn acquire_download_slot(
    slots: &Arc<DownloadLimiter>,
    control: &mut tokio::sync::watch::Receiver<DownloadCommand>,
) -> Result<DownloadPermit, DownloadCommand> {
    match wait_until_running(control).await {
        DownloadCommand::Running => {}
        command => return Err(command),
    }
    loop {
        let mut active = slots.active.load(Ordering::Acquire);
        while active < slots.maximum.load(Ordering::Acquire) {
            match slots.active.compare_exchange_weak(
                active,
                active + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(DownloadPermit(Arc::clone(slots))),
                Err(actual) => active = actual,
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(80)) => {},
            changed = control.changed() => {
                if changed.is_err() { return Err(DownloadCommand::Cancelled); }
                let command = *control.borrow_and_update();
                if command != DownloadCommand::Running { return Err(command); }
            }
        }
    }
}

fn playlist_child_job_id(parent_id: u64, entry_index: usize) -> u64 {
    // Derive a stable, namespaced staging ID from the parent and original
    // playlist index. Mixing the full parent ID also keeps imported history
    // IDs outside the usual low range from triggering debug-only panics.
    let mut value = parent_id.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (entry_index as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 30;
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^= value >> 31;
    value | (1_u64 << 63)
}

fn current_unix_time_100ns() -> u64 {
    let ticks = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        / 100;
    ticks.min(u64::MAX as u128) as u64
}

async fn load_or_create_playlist_manifest(
    yt: &YtDlp,
    source_url: &str,
    manifest_path: &Path,
    control: &mut tokio::sync::watch::Receiver<DownloadCommand>,
) -> Result<PlaylistDownloadManifest, YtDlpError> {
    match tokio::fs::read(manifest_path).await {
        Ok(bytes) => {
            let mut manifest: PlaylistDownloadManifest = match serde_json::from_slice(&bytes) {
                Ok(manifest) => manifest,
                Err(error) => {
                    let timestamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos();
                    let quarantine = manifest_path.with_file_name(format!(
                        "{}.corrupt-{timestamp}",
                        manifest_path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("playlist-manifest")
                    ));
                    tokio::fs::rename(manifest_path, quarantine).await?;
                    crate::diagnostic_log!(
                        "Bozuk playlist manifest'i karantinaya alındı; liste yeniden taranacak: {error}"
                    );
                    let manifest = PlaylistDownloadManifest {
                        version: 1,
                        source_url: source_url.to_string(),
                        created_at_unix_100ns: current_unix_time_100ns(),
                        entries: yt.playlist_entries_controlled(source_url, control).await?,
                        completed_indices: std::collections::HashSet::new(),
                    };
                    persist_playlist_manifest(manifest_path, &manifest).await?;
                    return Ok(manifest);
                }
            };
            if manifest.source_url != source_url {
                return Err(YtDlpError::Failed(
                    "Playlist resume manifest does not match this download".into(),
                ));
            }
            if manifest.version != 1 || manifest.entries.is_empty() {
                let manifest = PlaylistDownloadManifest {
                    version: 1,
                    source_url: source_url.to_string(),
                    created_at_unix_100ns: current_unix_time_100ns(),
                    entries: yt.playlist_entries_controlled(source_url, control).await?,
                    completed_indices: std::collections::HashSet::new(),
                };
                persist_playlist_manifest(manifest_path, &manifest).await?;
                return Ok(manifest);
            }
            if manifest.created_at_unix_100ns == 0 {
                // Older manifests predate crash-window recovery. Start a new
                // observation window now rather than mistaking an unrelated
                // older download in the same folder for a completed child.
                manifest.created_at_unix_100ns = current_unix_time_100ns();
                persist_playlist_manifest(manifest_path, &manifest).await?;
            }
            Ok(manifest)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let manifest = PlaylistDownloadManifest {
                version: 1,
                source_url: source_url.to_string(),
                created_at_unix_100ns: current_unix_time_100ns(),
                entries: yt.playlist_entries_controlled(source_url, control).await?,
                completed_indices: std::collections::HashSet::new(),
            };
            persist_playlist_manifest(manifest_path, &manifest).await?;
            Ok(manifest)
        }
        Err(error) => Err(YtDlpError::Io(error)),
    }
}

async fn persist_playlist_manifest(
    path: &Path,
    manifest: &PlaylistDownloadManifest,
) -> Result<(), YtDlpError> {
    let bytes =
        serde_json::to_vec(manifest).map_err(|error| YtDlpError::Failed(error.to_string()))?;
    let temp = path.with_extension("json.tmp");
    tokio::fs::write(&temp, bytes).await?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let moved = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if moved == 0 {
            return Err(YtDlpError::Io(std::io::Error::last_os_error()));
        }
    }
    #[cfg(not(windows))]
    tokio::fs::rename(&temp, path).await?;
    Ok(())
}

async fn playlist_entry_output_is_published(
    output_dir: &Path,
    entry: &alt2_core::PlaylistEntry,
    manifest_created_at_100ns: u64,
) -> bool {
    let Some(id) = entry.id.as_deref() else {
        return false;
    };
    let marker = format!("[{id}].");
    let Ok(mut files) = tokio::fs::read_dir(output_dir).await else {
        return false;
    };
    while let Ok(Some(file)) = files.next_entry().await {
        let name = file.file_name().to_string_lossy().into_owned();
        if !name.contains(&marker) || name.ends_with(".part") {
            continue;
        }
        let Ok(metadata) = file.metadata().await else {
            continue;
        };
        if !metadata.is_file() || metadata.len() == 0 {
            continue;
        }
        let modified_100ns = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| (duration.as_nanos() / 100).min(u64::MAX as u128) as u64);
        if modified_100ns.is_some_and(|modified| modified >= manifest_created_at_100ns) {
            return true;
        }
    }
    false
}

async fn download_playlist_independent(
    context: PlaylistDownloadContext<'_>,
) -> Result<PathBuf, YtDlpError> {
    let PlaylistDownloadContext {
        id,
        source_url,
        output_dir,
        option,
        yt,
        parent_control,
        slots,
        weak,
        english,
    } = context;
    tokio::fs::create_dir_all(output_dir).await?;
    let manifest_path = output_dir.join(format!(".alt2-playlist-{id}.json"));
    let mut enumeration_control = parent_control.clone();
    let mut manifest =
        load_or_create_playlist_manifest(yt, source_url, &manifest_path, &mut enumeration_control)
            .await?;
    let mut recovered_checkpoint = false;
    for entry in &manifest.entries {
        if !manifest.completed_indices.contains(&entry.index)
            && playlist_entry_output_is_published(output_dir, entry, manifest.created_at_unix_100ns)
                .await
        {
            manifest.completed_indices.insert(entry.index);
            recovered_checkpoint = true;
        }
    }
    if recovered_checkpoint {
        // A process can die after yt-dlp has moved the completed output into
        // place but before the parent manifest checkpoint is flushed. The
        // stable yt-dlp video ID in the final filename closes that window.
        persist_playlist_manifest(&manifest_path, &manifest).await?;
    }
    let entries = Arc::new(manifest.entries.clone());
    let completed = Arc::new(std::sync::Mutex::new(manifest.completed_indices.clone()));
    let manifest_write_lock = Arc::new(tokio::sync::Mutex::new(()));
    let progress = Arc::new(std::sync::Mutex::new(
        std::collections::HashMap::<usize, f32>::new(),
    ));
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let failures = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let total = entries.len();
    // Keep five lightweight waiters alive so increasing the user's global
    // concurrency setting while a playlist is active takes effect immediately.
    // The shared limiter still bounds actual child processes to 1–5.
    let worker_count = 5;
    let mut workers = JoinSet::new();

    for _ in 0..worker_count {
        let entries = Arc::clone(&entries);
        let completed = Arc::clone(&completed);
        let manifest_write_lock = Arc::clone(&manifest_write_lock);
        let progress = Arc::clone(&progress);
        let next = Arc::clone(&next);
        let active = Arc::clone(&active);
        let failures = Arc::clone(&failures);
        let mut control = parent_control.clone();
        let slots = Arc::clone(slots);
        let yt = yt.clone();
        let option = option.clone();
        let output_dir = output_dir.to_path_buf();
        let manifest_path = manifest_path.clone();
        let manifest_template = manifest.clone();
        let weak = weak.clone();

        workers.spawn(async move {
            loop {
                let index = next.fetch_add(1, Ordering::AcqRel);
                let Some(entry) = entries.get(index).cloned() else {
                    return Ok::<(), YtDlpError>(());
                };
                if completed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .contains(&entry.index)
                {
                    continue;
                }

                let child_id = playlist_child_job_id(id, entry.index);
                let mut attempts = 0_u32;
                let result = loop {
                    let permit = match acquire_download_slot(&slots, &mut control).await {
                        Ok(permit) => permit,
                        Err(command) => {
                            break Err(match command {
                                DownloadCommand::Paused => YtDlpError::Paused,
                                DownloadCommand::Cancelled => YtDlpError::Cancelled,
                                DownloadCommand::Running => continue,
                            });
                        }
                    };
                    active.fetch_add(1, Ordering::AcqRel);
                    let mut child_control = control.clone();
                    let progress_values = Arc::clone(&progress);
                    let completed_values = Arc::clone(&completed);
                    let active_values = Arc::clone(&active);
                    let weak_progress = weak.clone();
                    let current_index = entry.index;
                    let on_progress = move |sample: Progress| {
                        progress_values
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .insert(current_index, sample.percent.clamp(0.0, 100.0));
                        let completed_count = completed_values
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .len();
                        let active_count = active_values.load(Ordering::Acquire);
                        let partial = progress_values
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .values()
                            .sum::<f32>()
                            / 100.0;
                        let aggregate = ((completed_count as f32 + partial) / total as f32)
                            .clamp(0.0, 0.999);
                        let _ = weak_progress.upgrade_in_event_loop(move |ui| {
                            on_playlist_progress(
                                &ui,
                                id,
                                aggregate,
                                completed_count,
                                total,
                                active_count,
                                english,
                            );
                        });
                    };
                    let attempt = yt
                        .download_controlled(
                            &entry.url,
                            &output_dir,
                            &option,
                            DownloadJob {
                                id: child_id,
                                is_playlist: false,
                            },
                            &mut child_control,
                            on_progress,
                        )
                        .await;
                    active.fetch_sub(1, Ordering::AcqRel);
                    drop(permit);
                    match attempt {
                        Ok(path) => break Ok(path),
                        Err(error) if error.is_retryable() && attempts < 3 => {
                            attempts += 1;
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(500 * (1_u64 << attempts))) => {},
                                changed = child_control.changed() => {
                                    if changed.is_err() { break Err(YtDlpError::Cancelled); }
                                    match *child_control.borrow_and_update() {
                                        DownloadCommand::Running => {},
                                        DownloadCommand::Paused => break Err(YtDlpError::Paused),
                                        DownloadCommand::Cancelled => break Err(YtDlpError::Cancelled),
                                    }
                                }
                            }
                        }
                        Err(error) => break Err(error),
                    }
                };
                match result {
                    Ok(_) => {
                        completed
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .insert(entry.index);
                        progress
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .remove(&entry.index);
                        let mut updated = manifest_template.clone();
                        let _write_guard = manifest_write_lock.lock().await;
                        updated.completed_indices = completed
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .clone();
                        persist_playlist_manifest(&manifest_path, &updated).await?;
                        let completed_count = updated.completed_indices.len();
                        let active_count = active.load(Ordering::Acquire);
                        let aggregate = completed_count as f32 / total as f32;
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            on_playlist_progress(
                                &ui,
                                id,
                                aggregate,
                                completed_count,
                                total,
                                active_count,
                                english,
                            );
                        });
                    }
                    Err(YtDlpError::Paused) => return Err(YtDlpError::Paused),
                    Err(YtDlpError::Cancelled) => return Err(YtDlpError::Cancelled),
                    Err(error) => {
                        progress
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .remove(&entry.index);
                        failures
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(format!("{}: {}", entry.title, error));
                    }
                }
            }
        });
    }

    let mut interrupted = None;
    let mut worker_error = None;
    while let Some(result) = workers.join_next().await {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(YtDlpError::Paused)) => {
                if interrupted.is_none() {
                    interrupted = Some(DownloadCommand::Paused);
                }
            }
            Ok(Err(YtDlpError::Cancelled)) => interrupted = Some(DownloadCommand::Cancelled),
            Ok(Err(error)) => worker_error = Some(error),
            Err(error) => {
                worker_error = Some(YtDlpError::Failed(format!(
                    "Playlist worker failed: {error}"
                )));
            }
        }
    }

    if interrupted == Some(DownloadCommand::Cancelled) {
        let _ = tokio::fs::remove_file(&manifest_path).await;
        for entry in entries.iter() {
            if !completed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&entry.index)
            {
                let child_id = playlist_child_job_id(id, entry.index);
                cleanup_ytdlp_job(output_dir, child_id).await;
            }
        }
        return Err(YtDlpError::Cancelled);
    }

    if let Some(error) = worker_error {
        return Err(error);
    }

    if interrupted == Some(DownloadCommand::Paused) {
        return Err(YtDlpError::Paused);
    }

    let completed_count = completed
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .len();
    let failures = failures
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    if !failures.is_empty() {
        return Err(YtDlpError::Failed(format!(
            "{completed_count}/{total} videos completed; {} failed: {}",
            failures.len(),
            failures.join("; ")
        )));
    }
    let _ = tokio::fs::remove_file(&manifest_path).await;
    Ok(output_dir.to_path_buf())
}

fn normalize_shortcut_key(key: &str) -> Option<String> {
    if key == " " || key.eq_ignore_ascii_case("space") {
        return Some("Space".into());
    }

    let key = key.trim();
    if key.eq_ignore_ascii_case("DoubleAlt") {
        return Some("DoubleAlt".into());
    }
    if key.eq_ignore_ascii_case("Disabled") || key.eq_ignore_ascii_case("None") {
        return Some("Disabled".into());
    }
    if key.eq_ignore_ascii_case("ControlR") || key.eq_ignore_ascii_case("RightCtrl") {
        return Some("RightCtrl".into());
    }
    for (alias, canonical) in [
        ("Control", "LeftCtrl"),
        ("ControlL", "LeftCtrl"),
        ("Alt", "LeftAlt"),
        ("AltL", "LeftAlt"),
        ("AltGr", "RightAlt"),
        ("AltR", "RightAlt"),
        ("Shift", "LeftShift"),
        ("ShiftL", "LeftShift"),
        ("ShiftR", "RightShift"),
        ("Meta", "LeftWin"),
        ("MetaL", "LeftWin"),
        ("MetaR", "RightWin"),
    ] {
        if key.eq_ignore_ascii_case(alias) {
            return Some(canonical.into());
        }
    }
    if key.len() == 1 && key.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(key.to_ascii_uppercase());
    }

    // Slint reports printable keys as their text glyph. Keep these names
    // canonical so the same settings representation can be persisted and
    // converted to Windows virtual-key codes below.
    if key.chars().count() == 1 {
        return match key {
            ";" | ":" => Some("Semicolon".into()),
            "=" | "+" => Some("Equal".into()),
            "," | "<" => Some("Comma".into()),
            "-" | "_" => Some("Minus".into()),
            "." | ">" => Some("Period".into()),
            "/" | "?" => Some("Slash".into()),
            "`" | "~" => Some("Grave".into()),
            "[" | "{" => Some("LeftBracket".into()),
            "\\" | "|" => Some("Backslash".into()),
            "]" | "}" => Some("RightBracket".into()),
            "'" | "\"" => Some("Apostrophe".into()),
            _ => None,
        };
    }

    let upper = key.to_ascii_uppercase();
    for (normalized, canonical) in [
        ("ESCAPE", "Escape"),
        ("BACKSPACE", "Backspace"),
        ("CAPSLOCK", "CapsLock"),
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
        ("PRINTSCREEN", "PrintScreen"),
        ("SCROLLLOCK", "ScrollLock"),
        ("PAUSE", "Pause"),
        ("NUMLOCK", "NumLock"),
        ("MENU", "Menu"),
        ("SEMICOLON", "Semicolon"),
        ("EQUAL", "Equal"),
        ("COMMA", "Comma"),
        ("MINUS", "Minus"),
        ("PERIOD", "Period"),
        ("SLASH", "Slash"),
        ("GRAVE", "Grave"),
        ("LEFTBRACKET", "LeftBracket"),
        ("BACKSLASH", "Backslash"),
        ("RIGHTBRACKET", "RightBracket"),
        ("APOSTROPHE", "Apostrophe"),
        ("LEFTCTRL", "LeftCtrl"),
        ("RIGHTCTRL", "RightCtrl"),
        ("LEFTALT", "LeftAlt"),
        ("RIGHTALT", "RightAlt"),
        ("LEFTSHIFT", "LeftShift"),
        ("RIGHTSHIFT", "RightShift"),
        ("LEFTWIN", "LeftWin"),
        ("RIGHTWIN", "RightWin"),
        ("NUMPAD0", "Numpad0"),
        ("NUMPAD1", "Numpad1"),
        ("NUMPAD2", "Numpad2"),
        ("NUMPAD3", "Numpad3"),
        ("NUMPAD4", "Numpad4"),
        ("NUMPAD5", "Numpad5"),
        ("NUMPAD6", "Numpad6"),
        ("NUMPAD7", "Numpad7"),
        ("NUMPAD8", "Numpad8"),
        ("NUMPAD9", "Numpad9"),
        ("NUMPADMULTIPLY", "NumpadMultiply"),
        ("NUMPADADD", "NumpadAdd"),
        ("NUMPADSEPARATOR", "NumpadSeparator"),
        ("NUMPADSUBTRACT", "NumpadSubtract"),
        ("NUMPADDECIMAL", "NumpadDecimal"),
        ("NUMPADDIVIDE", "NumpadDivide"),
        ("MULTIPLY", "NumpadMultiply"),
        ("ADD", "NumpadAdd"),
        ("SEPARATOR", "NumpadSeparator"),
        ("SUBTRACT", "NumpadSubtract"),
        ("DECIMAL", "NumpadDecimal"),
        ("DIVIDE", "NumpadDivide"),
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
    let key = normalize_shortcut_key(key).ok_or_else(|| "desteklenmeyen tuş".to_string())?;
    if key == "Disabled" && modifiers == 0 {
        return Ok(hotkey::DISABLED_SHORTCUT);
    }
    if modifiers & !0x1F != 0 {
        return Err("geçersiz değiştirici tuş".into());
    }

    let virtual_key = match key.as_str() {
        "Escape" => 0x1B,
        "LeftCtrl" => 0xA2,
        "RightCtrl" => 0xA3,
        "LeftAlt" => 0xA4,
        "RightAlt" => 0xA5,
        "LeftShift" => 0xA0,
        "RightShift" => 0xA1,
        "LeftWin" => 0x5B,
        "RightWin" => 0x5C,
        "Space" => 0x20,
        "Backspace" => 0x08,
        "CapsLock" => 0x14,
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
        "PrintScreen" => 0x2C,
        "ScrollLock" => 0x91,
        "Pause" => 0x13,
        "NumLock" => 0x90,
        "Menu" => 0x5D,
        "Semicolon" => 0xBA,
        "Equal" => 0xBB,
        "Comma" => 0xBC,
        "Minus" => 0xBD,
        "Period" => 0xBE,
        "Slash" => 0xBF,
        "Grave" => 0xC0,
        "LeftBracket" => 0xDB,
        "Backslash" => 0xDC,
        "RightBracket" => 0xDD,
        "Apostrophe" => 0xDE,
        key if key.starts_with("Numpad") && key.len() == 7 => {
            0x60 + key[6..]
                .parse::<u16>()
                .map_err(|_| "geçersiz sayısal tuş")?
        }
        "NumpadMultiply" => 0x6A,
        "NumpadAdd" => 0x6B,
        "NumpadSeparator" => 0x6C,
        "NumpadSubtract" => 0x6D,
        "NumpadDecimal" => 0x6E,
        "NumpadDivide" => 0x6F,
        key if key.starts_with('F') => {
            0x70 + key[1..].parse::<u16>().map_err(|_| "geçersiz F tuşu")? - 1
        }
        key if key.len() == 1 => key.as_bytes()[0] as u16,
        _ => return Err("desteklenmeyen tuş".into()),
    };
    let base_modifiers = modifiers & 0x0F;
    if is_reserved_shortcut(virtual_key, base_modifiers) {
        return Err("Windows tarafından ayrılmış bir kısayol; başka bir tuş deneyin".into());
    }
    let primary_modifier = match virtual_key {
        0xA0 | 0xA1 => hotkey::MOD_SHIFT,
        0xA2 | 0xA3 => hotkey::MOD_CONTROL,
        0xA4 | 0xA5 => hotkey::MOD_ALT,
        0x5B | 0x5C => hotkey::MOD_WIN,
        _ => 0,
    };
    if primary_modifier != 0 && base_modifiers & primary_modifier != 0 {
        return Err("bir değiştirici tuş kendi grubuyla birlikte kullanılamaz".into());
    }
    Ok(hotkey::encode_shortcut(virtual_key, modifiers))
}

fn shortcut_conflicts(
    left_key: &str,
    left_modifiers: u8,
    right_key: &str,
    right_modifiers: u8,
) -> bool {
    match (
        shortcut_code(left_key, left_modifiers),
        shortcut_code(right_key, right_modifiers),
    ) {
        (Ok(left), Ok(right)) => left != hotkey::DISABLED_SHORTCUT && left == right,
        _ => false,
    }
}

fn is_reserved_shortcut(virtual_key: u16, modifiers: u8) -> bool {
    let ctrl_alt = hotkey::MOD_CONTROL | hotkey::MOD_ALT;
    virtual_key == 0x7B // F12 is reserved for system debugging
        || (virtual_key == 0x2E && modifiers == ctrl_alt) // Ctrl+Alt+Delete
        || (virtual_key == 0x4C && modifiers == hotkey::MOD_WIN) // Win+L
        || (virtual_key == 0x09 && modifiers == hotkey::MOD_ALT) // Alt+Tab
        || (virtual_key == 0x1B && modifiers == hotkey::MOD_CONTROL) // Ctrl+Esc
}

fn shortcut_label(key: &str, modifiers: u8) -> String {
    if key == "DoubleAlt" {
        return "Alt (çift basış)".into();
    }
    if key == "Disabled" {
        return "Kapalı".into();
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
    parts.push(
        match key {
            "Space" => "Space",
            "LeftCtrl" => "Left Ctrl",
            "RightCtrl" => "Right Ctrl",
            "LeftAlt" => "Left Alt",
            "RightAlt" => "Right Alt",
            "LeftShift" => "Left Shift",
            "RightShift" => "Right Shift",
            "LeftWin" => "Left Win",
            "RightWin" => "Right Win",
            other => other,
        }
        .to_string(),
    );
    let mut label = parts.join(" + ");
    if modifiers & hotkey::MOD_DOUBLE_TAP != 0 {
        label.push_str(" (double press)");
    }
    label
}

fn shortcut_label_for(key: &str, modifiers: u8, language: i32) -> String {
    match (language, key) {
        (1, "DoubleAlt") => "Alt (double press)".into(),
        (1, "Disabled") => "Disabled".into(),
        _ => shortcut_label(key, modifiers),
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

fn friendly_error(message: &str, language: i32) -> String {
    let lower = message.to_ascii_lowercase();
    let english = language == 1;
    let (turkish, translated) = if lower.contains("invalid url")
        || lower.contains("geçersiz veya desteklenmeyen bağlantı")
    {
        (
            "Bağlantı geçersiz. HTTP veya HTTPS adresini kontrol edin.",
            "The link is invalid. Check that it is an HTTP or HTTPS address.",
        )
    } else if lower.contains("html page") || lower.contains("not downloadable") {
        (
            "Bu adres bir dosya yerine web sayfası döndürdü.",
            "This address returned a web page instead of a downloadable file.",
        )
    } else if lower.contains("unsupported url")
        || lower.contains("this link is not supported")
        || lower.contains("unsupported site")
        || lower.contains("no suitable extractor")
    {
        (
            "Bu bağlantı desteklenmiyor. yt-dlp'yi güncelleyip tekrar deneyin.",
            "This link is not supported. Update yt-dlp and try again.",
        )
    } else if lower.contains("http error 403") || lower.contains("forbidden") {
        (
            "Kaynak erişimi reddetti. İçeriğin erişilebilir olduğunu ve oturum gerektirmediğini kontrol edin.",
            "The source denied access. Check that the content is available and whether sign-in is required.",
        )
    } else if lower.contains("http error 404") || lower.contains("http 404") {
        (
            "İçerik bulunamadı veya bağlantı artık geçerli değil.",
            "The content was not found or the link is no longer valid.",
        )
    } else if lower.contains("http error 429") || lower.contains("too many requests") {
        (
            "Kaynak çok fazla istek aldı. Biraz bekleyip tekrar deneyin.",
            "The source is rate-limiting requests. Wait a little and try again.",
        )
    } else if lower.contains("sign in")
        || lower.contains("login required")
        || lower.contains("private video")
        || lower.contains("members-only")
    {
        (
            "Bu içerik oturum açmayı gerektiriyor. Yalnızca kendi erişiminiz olan içerikleri kullanın.",
            "This content requires sign-in. Only process content you are authorized to access.",
        )
    } else if lower.contains("ffmpeg")
        && (lower.contains("not found")
            || lower.contains("not installed")
            || lower.contains("unable to obtain")
            || lower.contains("could not find"))
    {
        (
            "Bu işlem için FFmpeg gerekli. Ayarlar bölümünden yükleyin.",
            "FFmpeg is required for this operation. Install it from Settings.",
        )
    } else if lower.contains("requested format is not available")
        || lower.contains("no video formats found")
        || lower.contains("no formats found")
    {
        (
            "Kaynak indirilebilir bir medya biçimi sunmadı.",
            "The source did not expose a downloadable media format.",
        )
    } else if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("zaman aşımı")
    {
        (
            "Bağlantı zaman aşımına uğradı. Ağınızı kontrol edip tekrar deneyin.",
            "The connection timed out. Check your network and try again.",
        )
    } else if lower.contains("no space left") || lower.contains("disk full") {
        (
            "İndirme diski dolu. Boş alan açıp tekrar deneyin.",
            "The download drive is full. Free up space and try again.",
        )
    } else if lower.contains("access is denied") || lower.contains("permission denied") {
        (
            "Dosyaya erişilemiyor. Klasör izinlerini ve dosyanın kullanımda olup olmadığını kontrol edin.",
            "The file cannot be accessed. Check folder permissions and whether the file is in use.",
        )
    } else if lower.contains("response ended before the complete file")
        || lower.contains("connection reset")
        || lower.contains("connection aborted")
    {
        (
            "Bağlantı kesildi. İnternetinizi kontrol edip indirmeyi yeniden başlatın.",
            "The connection was interrupted. Check your network and retry the download.",
        )
    } else {
        return short_error(message);
    };
    if english {
        translated.to_string()
    } else {
        turkish.to_string()
    }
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
        acquire_download_slot, acquire_named_mutex, apply_audio_preferences,
        apply_preferred_format, build_media_options, clipboard_capture_is_recent,
        clipboard_capture_matches_url, clipboard_history_contains_recent_url,
        clipboard_history_entry_matches, clipboard_history_items_contain_recent_url,
        clipboard_history_timestamp_is_recent, current_unix_time_100ns, current_windows_time_100ns,
        decode_thumbnail, default_option_index, download_playlist_independent,
        find_named_executable, friendly_error, has_active_downloads, has_download_task,
        is_download_visible, language_preference_index, language_preference_value,
        load_or_create_playlist_manifest, localize_quality_label, migrate_default_quality,
        normalize_shortcut_key, parse_advanced_args, persist_playlist_manifest,
        playlist_child_job_id, selected_format, shortcut_code, shortcut_conflicts, shortcut_label,
        should_hide_visible_window, AppSettings, BarWindow, DownloadCommand, DownloadControl,
        DownloadEntry, DownloadLimiter, DownloadState, MediaInfo, PlaylistDownloadContext,
        PlaylistDownloadManifest, QualityOption, YtDlp, YtDlpError,
    };
    use crate::hotkey;
    use std::fs;
    use std::io::Cursor;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn compile_fake_ytdlp(directory: &Path) -> PathBuf {
        let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("core")
            .join("tests")
            .join("fixtures")
            .join("fake_ytdlp.rs");
        let fake = directory.join(if cfg!(windows) {
            "fake-ytdlp.exe"
        } else {
            "fake-ytdlp"
        });
        let output = std::process::Command::new("rustc")
            .args(["--edition=2021", "-O"])
            .arg(fixture)
            .arg("-o")
            .arg(&fake)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "fake yt-dlp compilation failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        fake
    }

    #[test]
    fn clipboard_auto_inspection_is_limited_to_the_five_second_window() {
        assert!(clipboard_capture_is_recent(Some(Instant::now())));
        assert!(!clipboard_capture_is_recent(Some(
            Instant::now() - std::time::Duration::from_secs(6)
        )));
        assert!(!clipboard_capture_is_recent(None));
    }

    #[test]
    fn running_clipboard_monitor_requires_the_exact_url_and_a_fresh_capture() {
        let now = Instant::now();
        let url = "https://example.com/video?id=42".to_string();
        let exact = (url.clone(), now - Duration::from_secs(5));
        assert!(clipboard_capture_matches_url(Some(&exact), &url, now));

        let different = ("https://example.com/video?id=43".to_string(), now);
        assert!(!clipboard_capture_matches_url(Some(&different), &url, now));

        let stale = (
            url.clone(),
            now - Duration::from_secs(5) - Duration::from_nanos(1),
        );
        assert!(!clipboard_capture_matches_url(Some(&stale), &url, now));
        assert!(!clipboard_capture_matches_url(None, &url, now));
    }

    #[test]
    fn clipboard_history_timestamp_accepts_only_the_latest_five_seconds() {
        let now = 134_100_000_000_000_000_i128;
        assert!(clipboard_history_timestamp_is_recent(now, now));
        assert!(clipboard_history_timestamp_is_recent(now, now - 50_000_000));
        assert!(!clipboard_history_timestamp_is_recent(
            now,
            now - 50_000_001
        ));
        assert!(!clipboard_history_timestamp_is_recent(now, now + 1));
    }

    #[test]
    fn clipboard_history_window_is_measured_at_process_start_not_query_completion() {
        let process_started = 134_100_000_000_000_000_i128;
        let copied_at = process_started - 49_000_000;
        let query_completed = process_started + 20_000_000;

        assert!(clipboard_history_timestamp_is_recent(
            process_started,
            copied_at
        ));
        assert!(!clipboard_history_timestamp_is_recent(
            query_completed,
            copied_at
        ));
    }

    #[test]
    fn clipboard_history_requires_an_exact_supported_url_and_a_valid_recent_timestamp() {
        let now = 134_100_000_000_000_000_i128;
        let url = "https://example.com/video?id=42";
        assert!(clipboard_history_entry_matches(
            url,
            Some("  https://example.com/video?id=42\n"),
            now,
            now - 50_000_000,
        ));
        assert!(!clipboard_history_entry_matches(
            url,
            Some("https://example.com/video?id=43"),
            now,
            now,
        ));
        assert!(!clipboard_history_entry_matches(url, None, now, now));
        assert!(!clipboard_history_entry_matches(
            url,
            Some(url),
            now,
            now - 50_000_001,
        ));
        assert!(!clipboard_history_entry_matches(
            url,
            Some(url),
            now,
            now + 1,
        ));
        assert!(!clipboard_history_entry_matches(
            url,
            Some(url),
            i128::MAX,
            i128::MIN,
        ));
    }

    #[test]
    fn unavailable_or_empty_clipboard_history_keeps_manual_submission_fallback() {
        let now = 134_100_000_000_000_000_i128;
        let url = "https://example.com/video?id=42";
        let recent = [(Some(url), now)];
        assert!(!clipboard_history_items_contain_recent_url(
            url, false, now, &recent,
        ));
        assert!(!clipboard_history_items_contain_recent_url(
            url,
            true,
            now,
            &[],
        ));
        assert!(!clipboard_history_items_contain_recent_url(
            url,
            true,
            now,
            &[(None, now)],
        ));
        assert!(!clipboard_history_items_contain_recent_url(
            url,
            true,
            now,
            &[(Some("not a URL"), now)],
        ));
        assert!(clipboard_history_items_contain_recent_url(
            url, true, now, &recent,
        ));
    }

    #[cfg(windows)]
    #[test]
    fn isolated_windows_clipboard_history_provider_roundtrip() {
        // This opt-in integration test must only be run in an isolated Windows
        // session (for example Windows Sandbox with clipboard redirection off).
        // It deliberately writes the clipboard, so normal workspace test runs
        // leave the user's clipboard untouched.
        if std::env::var_os("ALT2_RUN_ISOLATED_CLIPBOARD_TEST").as_deref()
            != Some(std::ffi::OsStr::new("1"))
        {
            return;
        }

        let url = "https://example.com/alt2-isolated-clipboard-history-test";
        let mut clipboard = arboard::Clipboard::new().expect("isolated clipboard is available");
        clipboard
            .set_text(url.to_string())
            .expect("write synthetic URL to isolated clipboard");
        drop(clipboard);

        let copied_at_reference = current_windows_time_100ns();
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            clipboard_history_contains_recent_url(url, copied_at_reference + 5_000_000),
            "Windows Clipboard History should expose the exact freshly copied URL"
        );

        std::thread::sleep(Duration::from_millis(5_100));
        assert!(
            !clipboard_history_contains_recent_url(url, current_windows_time_100ns()),
            "the same history item must no longer trigger automatic inspection after five seconds"
        );
    }

    #[tokio::test]
    async fn playlist_resume_manifest_roundtrips_completed_video_checkpoints() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-playlist-manifest-{unique}"));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(".alt2-playlist-1.json");
        let manifest = PlaylistDownloadManifest {
            version: 1,
            source_url: "https://example.com/playlist".into(),
            created_at_unix_100ns: current_unix_time_100ns(),
            entries: vec![alt2_core::PlaylistEntry {
                index: 1,
                title: "One".into(),
                id: Some("one".into()),
                url: "https://example.com/one".into(),
            }],
            completed_indices: [1].into_iter().collect(),
        };

        persist_playlist_manifest(&path, &manifest).await.unwrap();
        let (_control, mut receiver) = DownloadControl::new();
        let restored = load_or_create_playlist_manifest(
            &YtDlp::default(),
            "https://example.com/playlist",
            &path,
            &mut receiver,
        )
        .await
        .unwrap();
        assert_eq!(restored.entries, manifest.entries);
        assert_eq!(restored.completed_indices, manifest.completed_indices);

        let _ = fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn playlist_resume_manifest_rejects_a_different_source_url() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-playlist-source-{unique}"));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(".alt2-playlist-2.json");
        let manifest = PlaylistDownloadManifest {
            version: 1,
            source_url: "https://example.com/playlist-a".into(),
            created_at_unix_100ns: current_unix_time_100ns(),
            entries: vec![alt2_core::PlaylistEntry {
                index: 1,
                title: "One".into(),
                id: Some("one".into()),
                url: "https://example.com/one".into(),
            }],
            completed_indices: std::collections::HashSet::new(),
        };
        persist_playlist_manifest(&path, &manifest).await.unwrap();
        let (_control, mut receiver) = DownloadControl::new();
        let result = load_or_create_playlist_manifest(
            &YtDlp::default(),
            "https://example.com/playlist-b",
            &path,
            &mut receiver,
        )
        .await;
        assert!(result.is_err());
        let _ = fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn corrupt_playlist_manifest_is_quarantined_and_reenumerated() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-playlist-corrupt-{unique}"));
        fs::create_dir_all(&directory).unwrap();
        let manifest_path = directory.join(".alt2-playlist-77.json");
        fs::write(&manifest_path, b"{ definitely not json").unwrap();

        let (_control, mut receiver) = DownloadControl::new();
        let restored = load_or_create_playlist_manifest(
            &YtDlp::new(compile_fake_ytdlp(&directory)),
            "https://example.com/playlist",
            &manifest_path,
            &mut receiver,
        )
        .await
        .unwrap();
        assert_eq!(restored.entries.len(), 2);
        assert!(restored.completed_indices.is_empty());
        assert!(serde_json::from_slice::<PlaylistDownloadManifest>(
            &fs::read(&manifest_path).unwrap()
        )
        .is_ok());
        assert!(fs::read_dir(&directory).unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".corrupt-")
        }));
        let _ = fs::remove_dir_all(directory);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn playlist_parent_fans_out_fake_entries_and_publishes_all_video_files() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-playlist-parent-{unique}"));
        let output_dir = directory.join("downloads");
        fs::create_dir_all(&output_dir).unwrap();
        let mut yt = YtDlp::new(compile_fake_ytdlp(&directory));
        yt.extra_args.push("--fake-sleep-ms=200".into());
        let weak = slint::Weak::<BarWindow>::default();
        let (parent_control, parent_receiver) = DownloadControl::new();
        let _keep_control_alive = parent_control;
        let slots = Arc::new(DownloadLimiter {
            active: AtomicUsize::new(0),
            maximum: AtomicUsize::new(1),
        });
        let option = QualityOption {
            label: "Best".into(),
            args: Vec::new(),
        };

        let task = {
            let yt = yt.clone();
            let output_dir = output_dir.clone();
            let option = option.clone();
            let slots = Arc::clone(&slots);
            let weak = weak.clone();
            tokio::spawn(async move {
                download_playlist_independent(PlaylistDownloadContext {
                    id: 78,
                    source_url: "https://example.com/playlist",
                    output_dir: &output_dir,
                    option: &option,
                    yt: &yt,
                    parent_control: &parent_receiver,
                    slots: &slots,
                    weak: &weak,
                    english: true,
                })
                .await
            })
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while slots.active.load(Ordering::Acquire) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("first playlist child should acquire the single configured slot");
        slots.maximum.store(2, Ordering::Release);
        let mut observed_maximum = 0;
        while !task.is_finished() {
            observed_maximum = observed_maximum.max(slots.active.load(Ordering::Acquire));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        task.await.unwrap().unwrap();
        assert_eq!(
            observed_maximum, 2,
            "two playlist children should run concurrently"
        );

        let files = fs::read_dir(&output_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "mp4"))
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 2);
        assert!(files
            .iter()
            .any(|path| path.file_name().unwrap() == "one [one].mp4"));
        assert!(files
            .iter()
            .any(|path| path.file_name().unwrap() == "two [two].mp4"));
        assert!(!output_dir.join(".alt2-playlist-78.json").exists());
        assert_eq!(slots.active.load(Ordering::Acquire), 0);
        let _ = fs::remove_dir_all(directory);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn playlist_parent_pause_preserves_manifest_and_resume_finishes_remaining_children() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-playlist-parent-resume-{unique}"));
        let output_dir = directory.join("downloads");
        fs::create_dir_all(&output_dir).unwrap();
        let fake = compile_fake_ytdlp(&directory);
        let mut yt = YtDlp::new(&fake);
        yt.extra_args.push("--fake-sleep-ms=5000".into());
        let weak = slint::Weak::<BarWindow>::default();
        let (parent_control, parent_receiver) = DownloadControl::new();
        let slots = Arc::new(DownloadLimiter {
            active: AtomicUsize::new(0),
            maximum: AtomicUsize::new(2),
        });
        let option = QualityOption {
            label: "Best".into(),
            args: Vec::new(),
        };
        let source_url = "https://example.com/playlist".to_string();
        let task = {
            let yt = yt.clone();
            let output_dir = output_dir.clone();
            let option = option.clone();
            let slots = Arc::clone(&slots);
            let weak = weak.clone();
            tokio::spawn(async move {
                download_playlist_independent(PlaylistDownloadContext {
                    id: 79,
                    source_url: &source_url,
                    output_dir: &output_dir,
                    option: &option,
                    yt: &yt,
                    parent_control: &parent_receiver,
                    slots: &slots,
                    weak: &weak,
                    english: true,
                })
                .await
            })
        };

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let started = (1..=2)
                    .filter(|index| {
                        output_dir
                            .join(format!(".alt2-job-{}", playlist_child_job_id(79, *index)))
                            .join("partial.part")
                            .exists()
                    })
                    .count();
                if started > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("at least one child process should start");
        parent_control.command(DownloadCommand::Paused);
        assert!(matches!(task.await.unwrap(), Err(YtDlpError::Paused)));

        let manifest_path = output_dir.join(".alt2-playlist-79.json");
        assert!(manifest_path.exists());
        assert!((1..=2).any(|index| {
            output_dir
                .join(format!(".alt2-job-{}", playlist_child_job_id(79, index)))
                .join("partial.part")
                .exists()
        }));

        yt.extra_args.clear();
        let (_resume_control, resume_receiver) = DownloadControl::new();
        download_playlist_independent(PlaylistDownloadContext {
            id: 79,
            source_url: "https://example.com/playlist",
            output_dir: &output_dir,
            option: &option,
            yt: &yt,
            parent_control: &resume_receiver,
            slots: &slots,
            weak: &weak,
            english: true,
        })
        .await
        .unwrap();

        let files = fs::read_dir(&output_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "mp4"))
            .count();
        assert_eq!(files, 2);
        assert!(!manifest_path.exists());
        assert_eq!(slots.active.load(Ordering::Acquire), 0);
        let _ = fs::remove_dir_all(directory);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn playlist_parent_cancel_removes_unfinished_children_but_keeps_published_files() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-playlist-parent-cancel-{unique}"));
        let output_dir = directory.join("downloads");
        fs::create_dir_all(&output_dir).unwrap();
        let fake = compile_fake_ytdlp(&directory);
        let mut yt = YtDlp::new(fake);
        yt.extra_args.extend([
            "--fake-sleep-ms=5000".into(),
            "--fake-sleep-name=two".into(),
        ]);
        let weak = slint::Weak::<BarWindow>::default();
        let (parent_control, parent_receiver) = DownloadControl::new();
        let slots = Arc::new(DownloadLimiter {
            active: AtomicUsize::new(0),
            maximum: AtomicUsize::new(2),
        });
        let option = QualityOption {
            label: "Best".into(),
            args: Vec::new(),
        };
        let source_url = "https://example.com/playlist".to_string();
        let task = {
            let yt = yt.clone();
            let output_dir = output_dir.clone();
            let option = option.clone();
            let slots = Arc::clone(&slots);
            let weak = weak.clone();
            tokio::spawn(async move {
                download_playlist_independent(PlaylistDownloadContext {
                    id: 80,
                    source_url: &source_url,
                    output_dir: &output_dir,
                    option: &option,
                    yt: &yt,
                    parent_control: &parent_receiver,
                    slots: &slots,
                    weak: &weak,
                    english: true,
                })
                .await
            })
        };

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let first_published = output_dir.join("one [one].mp4").exists();
                let second_staging = output_dir
                    .join(format!(".alt2-job-{}", playlist_child_job_id(80, 2)))
                    .join("partial.part")
                    .exists();
                if first_published && second_staging {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("one video should publish while the second remains active");

        parent_control.command(DownloadCommand::Cancelled);
        assert!(matches!(task.await.unwrap(), Err(YtDlpError::Cancelled)));
        assert!(output_dir.join("one [one].mp4").exists());
        assert!(!output_dir
            .join(format!(".alt2-job-{}", playlist_child_job_id(80, 2)))
            .exists());
        assert!(!output_dir.join(".alt2-playlist-80.json").exists());
        assert_eq!(slots.active.load(Ordering::Acquire), 0);
        let _ = fs::remove_dir_all(directory);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn playlist_parent_isolates_failed_video_and_retry_skips_completed_checkpoint() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-playlist-parent-retry-{unique}"));
        let output_dir = directory.join("downloads");
        fs::create_dir_all(&output_dir).unwrap();
        let fake = compile_fake_ytdlp(&directory);
        let mut yt = YtDlp::new(&fake);
        yt.extra_args.push("--fake-fail-name=two".into());
        let weak = slint::Weak::<BarWindow>::default();
        let slots = Arc::new(DownloadLimiter {
            active: AtomicUsize::new(0),
            maximum: AtomicUsize::new(2),
        });
        let option = QualityOption {
            label: "Best".into(),
            args: Vec::new(),
        };
        let source_url = "https://example.com/playlist";
        let (_control, receiver) = DownloadControl::new();
        let first_result = download_playlist_independent(PlaylistDownloadContext {
            id: 81,
            source_url,
            output_dir: &output_dir,
            option: &option,
            yt: &yt,
            parent_control: &receiver,
            slots: &slots,
            weak: &weak,
            english: true,
        })
        .await;
        assert!(matches!(first_result, Err(YtDlpError::Failed(_))));
        assert!(output_dir.join("one [one].mp4").exists());
        let manifest_path = output_dir.join(".alt2-playlist-81.json");
        let manifest: PlaylistDownloadManifest =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        assert!(manifest.completed_indices.contains(&1));
        assert!(!manifest.completed_indices.contains(&2));

        yt.extra_args.clear();
        let (_retry_control, retry_receiver) = DownloadControl::new();
        download_playlist_independent(PlaylistDownloadContext {
            id: 81,
            source_url,
            output_dir: &output_dir,
            option: &option,
            yt: &yt,
            parent_control: &retry_receiver,
            slots: &slots,
            weak: &weak,
            english: true,
        })
        .await
        .unwrap();
        assert!(output_dir.join("one [one].mp4").exists());
        assert!(output_dir.join("two [two].mp4").exists());
        assert!(!manifest_path.exists());
        assert_eq!(slots.active.load(Ordering::Acquire), 0);
        let _ = fs::remove_dir_all(directory);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn playlist_resume_recovers_published_file_when_manifest_checkpoint_was_missed() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-playlist-crash-window-{unique}"));
        let output_dir = directory.join("downloads");
        fs::create_dir_all(&output_dir).unwrap();
        let log_path = directory.join("started.txt");
        let mut yt = YtDlp::new(compile_fake_ytdlp(&directory));
        yt.extra_args
            .push(format!("--fake-start-log={}", log_path.display()));
        let created_at_unix_100ns = current_unix_time_100ns().saturating_sub(10_000_000);
        let manifest = PlaylistDownloadManifest {
            version: 1,
            source_url: "https://example.com/playlist".into(),
            created_at_unix_100ns,
            entries: vec![
                alt2_core::PlaylistEntry {
                    index: 1,
                    title: "One".into(),
                    id: Some("one".into()),
                    url: "https://example.com/one".into(),
                },
                alt2_core::PlaylistEntry {
                    index: 2,
                    title: "Two".into(),
                    id: Some("two".into()),
                    url: "https://example.com/two".into(),
                },
            ],
            completed_indices: std::collections::HashSet::new(),
        };
        let manifest_path = output_dir.join(".alt2-playlist-82.json");
        persist_playlist_manifest(&manifest_path, &manifest)
            .await
            .unwrap();
        // Simulate yt-dlp publishing its final file immediately before the
        // parent process crashes and records the completed index.
        fs::write(output_dir.join("one [one].mp4"), b"already published").unwrap();

        let weak = slint::Weak::<BarWindow>::default();
        let (_control, receiver) = DownloadControl::new();
        let slots = Arc::new(DownloadLimiter {
            active: AtomicUsize::new(0),
            maximum: AtomicUsize::new(2),
        });
        let option = QualityOption {
            label: "Best".into(),
            args: Vec::new(),
        };
        download_playlist_independent(PlaylistDownloadContext {
            id: 82,
            source_url: "https://example.com/playlist",
            output_dir: &output_dir,
            option: &option,
            yt: &yt,
            parent_control: &receiver,
            slots: &slots,
            weak: &weak,
            english: true,
        })
        .await
        .unwrap();

        assert_eq!(fs::read_to_string(log_path).unwrap().trim(), "two");
        assert!(output_dir.join("one [one].mp4").exists());
        assert!(output_dir.join("two [two].mp4").exists());
        assert!(!manifest_path.exists());
        let _ = fs::remove_dir_all(directory);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn playlist_parent_reports_empty_playlist_without_creating_a_manifest() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-playlist-empty-{unique}"));
        let output_dir = directory.join("downloads");
        fs::create_dir_all(&output_dir).unwrap();
        let mut yt = YtDlp::new(compile_fake_ytdlp(&directory));
        yt.extra_args.push("--fake-empty-playlist".into());
        let weak = slint::Weak::<BarWindow>::default();
        let (_control, receiver) = DownloadControl::new();
        let slots = Arc::new(DownloadLimiter {
            active: AtomicUsize::new(0),
            maximum: AtomicUsize::new(2),
        });
        let option = QualityOption {
            label: "Best".into(),
            args: Vec::new(),
        };
        let result = download_playlist_independent(PlaylistDownloadContext {
            id: 83,
            source_url: "https://example.com/empty-playlist",
            output_dir: &output_dir,
            option: &option,
            yt: &yt,
            parent_control: &receiver,
            slots: &slots,
            weak: &weak,
            english: true,
        })
        .await;
        assert!(matches!(
            result,
            Err(YtDlpError::Failed(message)) if message.contains("no downloadable entries")
        ));
        assert!(!output_dir.join(".alt2-playlist-83.json").exists());
        assert_eq!(slots.active.load(Ordering::Acquire), 0);
        assert_eq!(fs::read_dir(&output_dir).unwrap().count(), 0);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn only_one_process_can_own_the_quick_bar_instance_mutex() {
        let name = format!("Local\\alt2.test.{}", std::process::id());
        let first = acquire_named_mutex(&name).unwrap();
        assert!(first.is_some());
        let second = acquire_named_mutex(&name).unwrap();
        assert!(second.is_none());
    }

    #[test]
    fn common_source_errors_are_short_and_localized_for_the_user() {
        assert_eq!(
            friendly_error("ERROR: HTTP Error 403: Forbidden", 0),
            "Kaynak erişimi reddetti. İçeriğin erişilebilir olduğunu ve oturum gerektirmediğini kontrol edin."
        );
        assert_eq!(
            friendly_error("ERROR: HTTP Error 404: Not Found", 1),
            "The content was not found or the link is no longer valid."
        );
        assert_eq!(
            friendly_error("ERROR: Requested format is not available", 1),
            "The source did not expose a downloadable media format."
        );
        assert_eq!(
            friendly_error("Could not resolve: This link is not supported.", 1),
            "This link is not supported. Update yt-dlp and try again."
        );
        assert_eq!(
            friendly_error(
                "The URL returned an HTML page instead of a downloadable file",
                0
            ),
            "Bu adres bir dosya yerine web sayfası döndürdü."
        );
    }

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
        let mut pe = vec![0_u8; 128];
        pe[..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&64_u32.to_le_bytes());
        pe[64..68].copy_from_slice(b"PE\0\0");
        fs::write(&executable, pe).unwrap();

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
        let (control, control_rx) = DownloadControl::new();
        let download = DownloadEntry {
            id: 1,
            title: "Video".into(),
            quality: "1080p (mp4)".into(),
            format: "MP4".into(),
            progress: 1.0,
            progress_detail: String::new(),
            speed: String::new(),
            eta: String::new(),
            state: DownloadState::Completed,
            hide_from_normal_view: true,
            file_path: Some(PathBuf::from("video.mp4")),
            abort_handle: None,
            thumbnail: None,
            source_url: "https://example.com/video".into(),
            option_args: Vec::new(),
            output_dir: PathBuf::from("downloads"),
            direct_file: false,
            is_playlist: false,
            playlist_count: 0,
            control,
            control_rx,
            completed_playlist_index: 0,
            current_playlist_index: None,
            format_progress: std::collections::HashMap::new(),
            last_history_persist: Instant::now(),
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
    fn multi_item_pages_offer_each_real_item_and_a_whole_playlist_choice() {
        let info: MediaInfo = serde_json::from_str(
            r#"{
                "title":"Collection",
                "_type":"playlist",
                "entries":[
                    {
                        "title":"Clip one",
                        "webpage_url":"https://www.youtube.com/watch?v=clip-one",
                        "formats":[{"format_id":"137","height":1080,"vcodec":"avc1","acodec":"none","fps":30}]
                    },
                    {
                        "title":"Clip two",
                        "webpage_url":"https://www.youtube.com/watch?v=clip-two",
                        "formats":[{"format_id":"136","height":720,"vcodec":"avc1","acodec":"none","fps":30}]
                    }
                ]
            }"#,
        )
        .unwrap();

        let (options, targets, media_count) = build_media_options(
            &info,
            "https://www.youtube.com/playlist?list=collection",
            "MP4",
            "MP3",
            "0",
        );

        assert_eq!(media_count, 2);
        assert_eq!(options.len(), targets.len());
        let first = options
            .iter()
            .position(|option| option.label.contains("Clip one"))
            .unwrap();
        assert_eq!(
            targets[first].as_ref().unwrap().url,
            "https://www.youtube.com/watch?v=clip-one"
        );
        assert!(!targets[first].as_ref().unwrap().is_playlist);

        let second = options
            .iter()
            .position(|option| option.label.contains("Clip two"))
            .unwrap();
        assert_eq!(
            targets[second].as_ref().unwrap().url,
            "https://www.youtube.com/watch?v=clip-two"
        );

        let whole_list = options
            .iter()
            .position(|option| option.label.starts_with("Tüm liste"))
            .unwrap();
        assert!(targets[whole_list].as_ref().unwrap().is_playlist);
        assert_eq!(targets[whole_list].as_ref().unwrap().playlist_count, 2);
    }

    #[test]
    fn multi_item_display_is_capped_at_thirty_while_whole_playlist_count_is_preserved() {
        let entries = (0..31)
            .map(|index| {
                serde_json::json!({
                    "title": format!("Clip {index}"),
                    "url": format!("https://www.youtube.com/watch?v=clip{index}"),
                    "formats": [{
                        "format_id": "18",
                        "height": 720,
                        "vcodec": "avc1",
                        "acodec": "mp4a.40.2"
                    }]
                })
            })
            .collect::<Vec<_>>();
        let info: MediaInfo = serde_json::from_value(serde_json::json!({
            "title": "Large collection",
            "_type": "playlist",
            "playlist_count": 6131,
            "entries": entries
        }))
        .unwrap();

        let (options, targets, media_count) = build_media_options(
            &info,
            "https://www.youtube.com/playlist?list=collection",
            "MP4",
            "MP3",
            "0",
        );

        assert_eq!(media_count, 30);
        assert_eq!(targets.len(), options.len());
        assert!(options
            .iter()
            .any(|option| option.label.contains("Clip 29")));
        assert!(!options
            .iter()
            .any(|option| option.label.contains("Clip 30")));
        let last_displayed = options
            .iter()
            .position(|option| option.label.contains("Clip 29"))
            .unwrap();
        assert_eq!(
            targets[last_displayed].as_ref().unwrap().url,
            "https://www.youtube.com/watch?v=clip29"
        );
        let whole_list = options
            .iter()
            .position(|option| option.label.starts_with("Tüm liste"))
            .unwrap();
        assert_eq!(targets[whole_list].as_ref().unwrap().playlist_count, 6131);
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
                "--remux-video".into(),
                "mp4".into(),
            ],
        };
        apply_preferred_format(&mut option, "WEBM");

        assert_eq!(option.label, "1080p (WEBM)");
        assert_eq!(selected_format(&option), "WEBM");
        assert!(option
            .args
            .windows(2)
            .any(|args| args == ["--remux-video", "webm"]));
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
    fn shortcut_capture_normalizes_keys_and_supports_single_keys_and_combinations() {
        assert_eq!(normalize_shortcut_key("k").as_deref(), Some("K"));
        assert_eq!(
            normalize_shortcut_key("doublealt").as_deref(),
            Some("DoubleAlt")
        );
        assert_eq!(
            normalize_shortcut_key("Disabled").as_deref(),
            Some("Disabled")
        );
        assert_eq!(normalize_shortcut_key("F12").as_deref(), Some("F12"));
        assert_eq!(normalize_shortcut_key(";").as_deref(), Some("Semicolon"));
        assert_eq!(normalize_shortcut_key("?").as_deref(), Some("Slash"));
        assert_eq!(
            normalize_shortcut_key("CapsLock").as_deref(),
            Some("CapsLock")
        );
        assert_eq!(
            normalize_shortcut_key("Numpad7").as_deref(),
            Some("Numpad7")
        );
        assert_eq!(
            normalize_shortcut_key("ControlR").as_deref(),
            Some("RightCtrl")
        );
        assert_eq!(
            normalize_shortcut_key("Control").as_deref(),
            Some("LeftCtrl")
        );
        assert_eq!(normalize_shortcut_key("Alt").as_deref(), Some("LeftAlt"));
        assert_eq!(normalize_shortcut_key("AltGr").as_deref(), Some("RightAlt"));
        assert_eq!(
            normalize_shortcut_key("ShiftR").as_deref(),
            Some("RightShift")
        );
        assert_eq!(normalize_shortcut_key("MetaR").as_deref(), Some("RightWin"));
        assert_eq!(normalize_shortcut_key("Escape").as_deref(), Some("Escape"));
        assert_eq!(
            shortcut_code("K", 0).unwrap(),
            hotkey::encode_shortcut(0x4B, 0)
        );
        assert_eq!(
            shortcut_code("K", hotkey::MOD_DOUBLE_TAP).unwrap(),
            hotkey::encode_shortcut(0x4B, hotkey::MOD_DOUBLE_TAP)
        );
        assert_eq!(
            shortcut_code("K", 1).unwrap(),
            hotkey::encode_shortcut(0x4B, 1)
        );
        for modifier in [
            hotkey::MOD_CONTROL,
            hotkey::MOD_ALT,
            hotkey::MOD_SHIFT,
            hotkey::MOD_WIN,
        ] {
            assert_eq!(
                shortcut_code("K", modifier).unwrap(),
                hotkey::encode_shortcut(0x4B, modifier)
            );
        }
        assert_eq!(
            shortcut_code(
                "K",
                hotkey::MOD_CONTROL | hotkey::MOD_ALT | hotkey::MOD_SHIFT | hotkey::MOD_WIN
            )
            .unwrap(),
            hotkey::encode_shortcut(0x4B, 0x0F)
        );
        assert_eq!(
            shortcut_code("Semicolon", 1).unwrap(),
            hotkey::encode_shortcut(0xBA, 1)
        );
        assert_eq!(
            shortcut_code("CapsLock", 0).unwrap(),
            hotkey::encode_shortcut(0x14, 0)
        );
        assert_eq!(
            shortcut_code("Numpad7", 1).unwrap(),
            hotkey::encode_shortcut(0x67, 1)
        );
        assert_eq!(
            shortcut_code("RightCtrl", 0).unwrap(),
            hotkey::encode_shortcut(0xA3, 0)
        );
        assert_eq!(
            shortcut_code("LeftCtrl", 0).unwrap(),
            hotkey::encode_shortcut(0xA2, 0)
        );
        assert_eq!(
            shortcut_code("LeftAlt", 0).unwrap(),
            hotkey::encode_shortcut(0xA4, 0)
        );
        assert_eq!(
            shortcut_code("RightAlt", 0).unwrap(),
            hotkey::encode_shortcut(0xA5, 0)
        );
        assert_eq!(
            shortcut_code("LeftShift", 0).unwrap(),
            hotkey::encode_shortcut(0xA0, 0)
        );
        assert_eq!(
            shortcut_code("RightShift", 0).unwrap(),
            hotkey::encode_shortcut(0xA1, 0)
        );
        assert_eq!(
            shortcut_code("LeftWin", 0).unwrap(),
            hotkey::encode_shortcut(0x5B, 0)
        );
        assert_eq!(
            shortcut_code("RightWin", 0).unwrap(),
            hotkey::encode_shortcut(0x5C, 0)
        );
        assert!(shortcut_code("Escape", 1).is_err());
        assert!(shortcut_code("L", hotkey::MOD_WIN).is_err());
        assert!(shortcut_code("Tab", hotkey::MOD_ALT).is_err());
        assert!(shortcut_code("Delete", hotkey::MOD_CONTROL | hotkey::MOD_ALT).is_err());
        assert!(shortcut_code("Escape", hotkey::MOD_CONTROL).is_err());
        assert!(shortcut_code("F12", 1).is_err());
        assert!(shortcut_code("RightCtrl", hotkey::MOD_CONTROL).is_err());
        let default_shortcut = normalize_shortcut_key("DoubleAlt").unwrap();
        assert_eq!(
            shortcut_code(&default_shortcut, 0).unwrap(),
            hotkey::DOUBLE_ALT
        );
        assert_eq!(
            shortcut_code("Disabled", 0).unwrap(),
            hotkey::DISABLED_SHORTCUT
        );
        assert_eq!(
            shortcut_label("K", hotkey::MOD_CONTROL | hotkey::MOD_SHIFT),
            "Ctrl + Shift + K"
        );
        assert_eq!(
            shortcut_label("K", hotkey::MOD_DOUBLE_TAP),
            "K (double press)"
        );
    }

    #[test]
    fn shortcut_profiles_reject_duplicate_active_bindings_but_allow_disabled_profiles() {
        assert!(shortcut_conflicts(
            "K",
            hotkey::MOD_CONTROL,
            "K",
            hotkey::MOD_CONTROL
        ));
        assert!(!shortcut_conflicts(
            "K",
            hotkey::MOD_CONTROL,
            "K",
            hotkey::MOD_SHIFT
        ));
        assert!(!shortcut_conflicts("Disabled", 0, "Disabled", 0));
        assert!(shortcut_conflicts("DoubleAlt", 0, "DoubleAlt", 0));
    }

    #[test]
    fn standard_104_key_keyboard_special_and_numpad_keys_have_windows_codes() {
        for (key, virtual_key) in [
            ("Escape", 0x1B),
            ("PrintScreen", 0x2C),
            ("Pause", 0x13),
            ("Menu", 0x5D),
            ("NumLock", 0x90),
            ("ScrollLock", 0x91),
            ("Numpad0", 0x60),
            ("Numpad9", 0x69),
            ("NumpadMultiply", 0x6A),
            ("NumpadAdd", 0x6B),
            ("NumpadSubtract", 0x6D),
            ("NumpadDecimal", 0x6E),
            ("NumpadDivide", 0x6F),
        ] {
            assert_eq!(
                shortcut_code(key, 0).unwrap(),
                hotkey::encode_shortcut(virtual_key, 0),
                "unexpected virtual-key code for {key}"
            );
        }
    }

    #[test]
    fn minimized_windows_are_restored_instead_of_toggled_hidden() {
        assert!(should_hide_visible_window(true, false));
        assert!(!should_hide_visible_window(true, true));
        assert!(!should_hide_visible_window(false, false));
    }

    #[test]
    fn active_downloads_include_queued_and_downloading_items_only() {
        let make_download = |state| {
            let (control, control_rx) = DownloadControl::new();
            DownloadEntry {
                id: 1,
                title: "Video".into(),
                quality: "1080p".into(),
                format: "MP4".into(),
                progress: 0.0,
                progress_detail: String::new(),
                speed: String::new(),
                eta: String::new(),
                state,
                hide_from_normal_view: false,
                file_path: None,
                abort_handle: None,
                thumbnail: None,
                source_url: "https://example.com/video".into(),
                option_args: Vec::new(),
                output_dir: PathBuf::from("downloads"),
                direct_file: false,
                is_playlist: false,
                playlist_count: 0,
                control,
                control_rx,
                completed_playlist_index: 0,
                current_playlist_index: None,
                format_progress: std::collections::HashMap::new(),
                last_history_persist: Instant::now(),
            }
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

    #[tokio::test]
    async fn scheduler_enforces_concurrency_and_paused_waiters_hold_no_slot() {
        let slots = Arc::new(DownloadLimiter::new(2));
        let first = acquire_download_slot(&slots, &mut DownloadControl::new().1)
            .await
            .unwrap();
        let second = acquire_download_slot(&slots, &mut DownloadControl::new().1)
            .await
            .unwrap();
        assert_eq!(slots.active.load(Ordering::Acquire), 2);

        let (control, mut receiver) = DownloadControl::new();
        let waiter_slots = Arc::clone(&slots);
        let waiter =
            tokio::spawn(async move { acquire_download_slot(&waiter_slots, &mut receiver).await });
        tokio::task::yield_now().await;
        control.command(crate::DownloadCommand::Paused);
        assert!(matches!(
            waiter.await.unwrap(),
            Err(crate::DownloadCommand::Paused)
        ));
        assert_eq!(slots.active.load(Ordering::Acquire), 2);

        drop(first);
        assert_eq!(slots.active.load(Ordering::Acquire), 1);
        drop(second);
        assert_eq!(slots.active.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn shared_limiter_bounds_mixed_queue_and_playlist_children_without_starvation() {
        let slots = Arc::new(DownloadLimiter {
            active: AtomicUsize::new(0),
            maximum: AtomicUsize::new(2),
        });
        let active = Arc::new(AtomicUsize::new(0));
        let observed_maximum = Arc::new(AtomicUsize::new(0));
        let mut workers = tokio::task::JoinSet::new();

        for _ in 0..8 {
            let slots = Arc::clone(&slots);
            let active = Arc::clone(&active);
            let observed_maximum = Arc::clone(&observed_maximum);
            workers.spawn(async move {
                let (_control, mut receiver) = DownloadControl::new();
                let _permit = acquire_download_slot(&slots, &mut receiver).await.unwrap();
                let current = active.fetch_add(1, Ordering::AcqRel) + 1;
                observed_maximum.fetch_max(current, Ordering::AcqRel);
                tokio::time::sleep(Duration::from_millis(10)).await;
                active.fetch_sub(1, Ordering::AcqRel);
            });
        }

        while let Some(result) = workers.join_next().await {
            result.unwrap();
        }
        assert_eq!(observed_maximum.load(Ordering::Acquire), 2);
        assert_eq!(active.load(Ordering::Acquire), 0);
        assert_eq!(slots.active.load(Ordering::Acquire), 0);
    }

    #[tokio::test]
    async fn scheduler_duplicate_guard_tracks_the_live_task_handle() {
        let task = tokio::spawn(std::future::pending::<()>());
        let running = Some(task.abort_handle());
        let idle = None;
        assert!(has_download_task(&running));
        assert!(!has_download_task(&idle));
        task.abort();
    }

    #[test]
    fn playlist_child_ids_are_stable_and_namespaced_from_parent_jobs() {
        let first = playlist_child_job_id(42, 1);
        assert_eq!(first, playlist_child_job_id(42, 1));
        assert_ne!(first, playlist_child_job_id(42, 2));
        assert_ne!(first, playlist_child_job_id(43, 1));
        assert_ne!(first, 42);
        assert_ne!(first, 43);
        assert_ne!(first & (1_u64 << 63), 0);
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
