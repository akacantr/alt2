#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod autostart;
mod backdrop;
mod downloader;
mod errors;
mod history;
mod hotkey;
mod queue;
mod state;
mod window_fix;
mod winutil;

use alt2_core::{cleanup_ytdlp_job, QualityOption};
use backdrop::BlurIntensity;
use history::{
    cleanup_unused_thumbnails, current_local_timestamp, filter_history, load_history,
    load_thumbnail_image, save_history, save_thumbnail_cache, HistoryRecord, HistoryStatus,
};
use queue::JobStatus;
use slint::{
    CloseRequestResponse, ComponentHandle, Image, ModelRc, PhysicalPosition, PhysicalSize,
    SharedString, Timer, TimerMode, VecModel,
};
use state::{
    config_dir_path, load_config, AnimationSpeed, AppConfig, AppState, AudioFormat, BarPosition,
    BrowserCookies, DefaultQuality, FilenameTemplate, GlassTint, MaxConcurrent, Phase,
    SharedConfig, SpeedLimit, ThemeMode, VideoContainer,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
use windows_sys::Win32::System::Threading::CreateMutexW;

slint::include_modules!();

const WINDOW_TITLE: &str = "alt2Window";
const HUD_WINDOW_TITLE: &str = "alt2Hud";
const HISTORY_WINDOW_TITLE: &str = "alt2History";
const SETTINGS_WINDOW_TITLE: &str = "alt2Settings";
const WINDOW_WIDTH: f32 = 620.0;
const WINDOW_HEIGHT: f32 = 420.0;
const HUD_WIDTH: f32 = 420.0;
const HUD_BAR_GAP_PX: f32 = 12.0;
const HISTORY_WIDTH: f32 = 660.0;
const HISTORY_HEIGHT: f32 = 540.0;
const SETTINGS_WIDTH: f32 = 580.0;
const SETTINGS_HEIGHT: f32 = 540.0;
const FOCUS_GRACE_PERIOD: Duration = Duration::from_millis(250);
const FOCUS_POLL_INTERVAL: Duration = Duration::from_millis(100);
const HUD_FAILURE_DISPLAY_DURATION: Duration = Duration::from_secs(3);
const INSTANCE_MUTEX_NAME: &str = "Local\\alt2.6C8F3F4A-QUICKBAR";

thread_local! {
    static STATE: RefCell<AppState> = RefCell::new(AppState::default());
    static FOCUS_TIMER: Timer = Timer::default();
    static HUD_PRUNE_TIMER: Timer = Timer::default();
}

fn with_state<R>(f: impl FnOnce(&mut AppState) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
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
    let name: Vec<u16> = INSTANCE_MUTEX_NAME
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

fn open_folder_in_explorer(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
}

fn copy_to_clipboard(text: &str) {
    if let Ok(mut cb) = arboard::Clipboard::new() {
        let _ = cb.set_text(text.to_string());
    }
}

fn read_clipboard_http_url() -> Option<String> {
    let mut clipboard = arboard::Clipboard::new().ok()?;
    let text = clipboard.get_text().ok()?;
    let trimmed = text.trim();
    if trimmed.len() <= 4096
        && !trimmed.chars().any(char::is_whitespace)
        && (trimmed.starts_with("http://") || trimmed.starts_with("https://"))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

// =============================================================================
// WINDOW GEOMETRY & DYNAMIC STACKING
// =============================================================================

fn compute_hud_rect(hud_ui: &DownloadHudWindow, cfg: &AppConfig, logical_h: f32) -> (i32, i32, u32, u32) {
    let scale = hud_ui.window().scale_factor().max(1.0);
    let (left, top, right, bottom) = winutil::work_area();
    let phys_w = (HUD_WIDTH * scale).round().max(1.0) as u32;
    let phys_h = (logical_h * scale).round().max(1.0) as u32;
    let margin = (cfg.edge_margin_px as f32 * scale).round() as i32;
    let x = left + ((right - left) - phys_w as i32) / 2;
    let y = (bottom - phys_h as i32 - margin).max(top);
    (x, y.max(0), phys_w, phys_h)
}

/// Computes `AppWindow` physical position & size. When `DownloadHudWindow` is
/// visible at the bottom, stacks `AppWindow` exactly 12 logical px above the
/// top edge of `DownloadHudWindow` so both stay cleanly visible and aligned.
fn compute_bar_rect(
    ui: &AppWindow,
    cfg: &AppConfig,
    hud_visible: bool,
    hud_height_px: f32,
) -> (i32, i32, u32, u32) {
    let scale = ui.window().scale_factor().max(1.0);
    let (left, top, right, bottom) = winutil::work_area();
    let phys_w = (WINDOW_WIDTH * scale).round().max(1.0) as u32;
    let phys_h = (WINDOW_HEIGHT * scale).round().max(1.0) as u32;
    let margin = (cfg.edge_margin_px as f32 * scale).round() as i32;
    let x = left + ((right - left) - phys_w as i32) / 2;

    let y = if hud_visible && hud_height_px > 0.0 && cfg.bar_position == BarPosition::BottomCenter {
        let hud_phys_h = (hud_height_px * scale).round() as i32;
        let hud_top = (bottom - hud_phys_h - margin).max(top);
        let gap = (HUD_BAR_GAP_PX * scale).round() as i32;
        (hud_top - gap - phys_h as i32).max(top)
    } else {
        match cfg.bar_position {
            BarPosition::BottomCenter => (bottom - phys_h as i32 - margin).max(top),
            BarPosition::Center => top + ((bottom - top) - phys_h as i32) / 2,
            BarPosition::TopCenter => top + margin,
        }
    };
    (x, y.max(0), phys_w, phys_h)
}

fn compute_centered_rect(scale: f32, logical_w: f32, logical_h: f32) -> (i32, i32, u32, u32) {
    let scale = scale.max(1.0);
    let (left, top, right, bottom) = winutil::work_area();
    let phys_w = (logical_w * scale).round().max(1.0) as u32;
    let phys_h = (logical_h * scale).round().max(1.0) as u32;
    let x = left + ((right - left) - phys_w as i32) / 2;
    let y = top + ((bottom - top) - phys_h as i32) / 2;
    (x, y.max(0), phys_w, phys_h)
}

fn apply_theme_to_all(
    ui: &AppWindow,
    hud_ui: &DownloadHudWindow,
    history_ui: &HistoryWindow,
    settings_ui: &SettingsWindow,
    is_light: bool,
) {
    ui.global::<Theme>().set_is_light(is_light);
    hud_ui.global::<Theme>().set_is_light(is_light);
    history_ui.global::<Theme>().set_is_light(is_light);
    settings_ui.global::<Theme>().set_is_light(is_light);
}

fn apply_bar_appearance(ui: &AppWindow, cfg: &AppConfig) {
    ui.set_blur_enabled(cfg.blur_intensity != BlurIntensity::Off);
    ui.set_tint_style(cfg.glass_tint.to_index());
    ui.set_anim_duration(cfg.animation_speed.duration_ms() as i64);
    ui.global::<Theme>().set_is_light(cfg.theme_mode.is_light());
}

fn apply_history_appearance(ui: &HistoryWindow, cfg: &AppConfig) {
    ui.set_blur_enabled(cfg.blur_intensity != BlurIntensity::Off);
    ui.set_tint_style_index(cfg.glass_tint.to_index());
    ui.set_anim_duration(cfg.animation_speed.duration_ms() as i64);
    ui.global::<Theme>().set_is_light(cfg.theme_mode.is_light());
}

// =============================================================================
// FOCUS WATCHER FOR QUICK BAR
// =============================================================================

fn start_focus_watcher(ui: &AppWindow) {
    let weak = ui.as_weak();
    FOCUS_TIMER.with(|timer| {
        timer.start(TimerMode::Repeated, FOCUS_POLL_INTERVAL, move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let should_check = with_state(|s| {
                if !s.is_visible {
                    return false;
                }
                let cfg = s.config_snapshot();
                if !cfg.auto_hide_on_focus_loss {
                    return false;
                }
                if s.bar_opened_at
                    .is_some_and(|opened| opened.elapsed() < FOCUS_GRACE_PERIOD)
                {
                    return false;
                }
                true
            });
            if !should_check {
                return;
            }
            if !winutil::is_foreground(WINDOW_TITLE) {
                hide_overlay_animated(&ui);
            }
        });
    });
}

fn stop_focus_watcher() {
    FOCUS_TIMER.with(|timer| timer.stop());
}

// =============================================================================
// QUICK BAR SHOW / HIDE / TOGGLE
// =============================================================================

fn show_overlay_with_backdrop(ui: &AppWindow) {
    let (already_visible, cfg, gen, hud_visible, hud_height_px) = with_state(|s| {
        s.bar_visibility_gen = s.bar_visibility_gen.wrapping_add(1);
        s.bar_opened_at = Some(Instant::now());
        (
            s.is_visible,
            s.config_snapshot(),
            s.bar_visibility_gen,
            s.hud_visible,
            s.hud_height_px,
        )
    });

    if already_visible {
        let _ = ui.hide();
        std::thread::sleep(Duration::from_millis(25));
    }

    let (x, y, w, h) = compute_bar_rect(ui, &cfg, hud_visible, hud_height_px);
    let capture = backdrop::capture_blurred_backdrop(x, y, w, h, cfg.blur_intensity);
    apply_bar_appearance(ui, &cfg);
    ui.set_backdrop_image(capture.image);
    ui.set_backdrop_luminance(capture.luminance);
    ui.set_is_open(false);
    ui.window().set_size(PhysicalSize::new(w, h));
    ui.window().set_position(PhysicalPosition::new(x, y));

    if cfg.auto_paste_clipboard
        && with_state(|s| s.phase == Phase::Idle)
        && ui.get_link_text().is_empty()
    {
        if let Some(url) = read_clipboard_http_url() {
            ui.set_link_text(url.into());
        }
    }

    let _ = ui.show();
    window_fix::install_beep_fix(WINDOW_TITLE);
    with_state(|s| s.is_visible = true);
    winutil::force_foreground(WINDOW_TITLE);
    start_focus_watcher(ui);

    let weak = ui.as_weak();
    Timer::single_shot(Duration::from_millis(16), move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let still_current = with_state(|s| s.bar_visibility_gen == gen && s.is_visible);
        if !still_current {
            return;
        }
        window_fix::install_beep_fix(WINDOW_TITLE);
        ui.set_is_open(true);
        winutil::force_foreground(WINDOW_TITLE);
        match with_state(|s| s.phase) {
            Phase::Idle => ui.invoke_focus_input(),
            Phase::Selecting => ui.invoke_focus_scope(),
            Phase::Analyzing => {}
        }
    });
}

fn finalize_hide_overlay(ui: &AppWindow) {
    let _ = ui.hide();
    with_state(|s| {
        s.is_visible = false;
        s.bar_opened_at = None;
        s.reset_to_idle();
        s.last_error = None;
    });
    ui.set_phase(AppPhase::Idle);
    ui.set_has_error(false);
    ui.set_error_summary(SharedString::new());
    ui.set_error_detail(SharedString::new());
    ui.set_format_items(ModelRc::default());
    ui.set_has_thumbnail(false);
}

fn hide_overlay_animated(ui: &AppWindow) {
    stop_focus_watcher();
    let (gen, anim_ms) = with_state(|s| {
        s.bar_visibility_gen = s.bar_visibility_gen.wrapping_add(1);
        (
            s.bar_visibility_gen,
            s.config_snapshot().animation_speed.duration_ms(),
        )
    });

    ui.set_is_open(false);
    if anim_ms == 0 {
        finalize_hide_overlay(ui);
        return;
    }

    let weak = ui.as_weak();
    Timer::single_shot(Duration::from_millis(anim_ms + 20), move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if with_state(|s| s.bar_visibility_gen == gen) {
            finalize_hide_overlay(&ui);
        }
    });
}

fn toggle_overlay(ui: &AppWindow) {
    let visible = with_state(|s| s.is_visible);
    if visible && !winutil::is_minimized(WINDOW_TITLE) {
        hide_overlay_animated(ui);
    } else {
        show_overlay_with_backdrop(ui);
    }
}

// =============================================================================
// COMPACT DOWNLOAD HUD WINDOW
// =============================================================================

fn refresh_hud(hud_ui: &DownloadHudWindow) {
    let (snap, cfg, was_visible) = with_state(|s| {
        let snap = s.queue.hud_snapshot();
        let cfg = s.config_snapshot();
        let was_visible = s.hud_visible;
        if snap.visible_jobs.is_empty() {
            s.hud_visible = false;
            s.hud_height_px = 0.0;
        } else {
            s.hud_visible = true;
            s.hud_height_px = snap.height_px;
        }
        (snap, cfg, was_visible)
    });

    hud_ui.set_anim_duration(cfg.animation_speed.duration_ms() as i64);

    if snap.visible_jobs.is_empty() {
        if was_visible {
            hud_ui.set_is_open(false);
            let weak = hud_ui.as_weak();
            let anim_ms = cfg.animation_speed.duration_ms();
            if anim_ms == 0 {
                let _ = hud_ui.hide();
                hud_ui.set_items(ModelRc::default());
                hud_ui.set_overflow_count(0);
            } else {
                Timer::single_shot(Duration::from_millis(anim_ms + 20), move || {
                    let Some(hud) = weak.upgrade() else {
                        return;
                    };
                    if with_state(|s| !s.hud_visible) {
                        let _ = hud.hide();
                        hud.set_items(ModelRc::default());
                        hud.set_overflow_count(0);
                    }
                });
            }
        }
        return;
    }

    let items: Vec<HudItem> = snap
        .visible_jobs
        .into_iter()
        .map(|j| HudItem {
            id: j.id as i32,
            title: j.title.into(),
            progress_text: j.progress_text.into(),
            download_progress: j.download_progress,
            convert_progress: j.convert_progress,
            is_queued: j.is_queued,
            is_failed: j.is_failed,
            error_summary: j.error_summary.into(),
        })
        .collect();

    hud_ui.set_items(ModelRc::new(VecModel::from(items)));
    hud_ui.set_overflow_count(snap.overflow_count as i32);
    hud_ui.set_hud_height(snap.height_px);

    let (x, y, w, h) = compute_hud_rect(hud_ui, &cfg, snap.height_px);
    hud_ui.window().set_size(PhysicalSize::new(w, h));
    hud_ui.window().set_position(PhysicalPosition::new(x, y));

    if !was_visible {
        hud_ui.set_is_open(false);
        let _ = hud_ui.show();
        winutil::set_no_activate(HUD_WINDOW_TITLE);
        let weak = hud_ui.as_weak();
        Timer::single_shot(Duration::from_millis(16), move || {
            if let Some(hud) = weak.upgrade() {
                if with_state(|s| s.hud_visible) {
                    winutil::set_no_activate(HUD_WINDOW_TITLE);
                    hud.set_is_open(true);
                }
            }
        });
    } else {
        winutil::set_no_activate(HUD_WINDOW_TITLE);
        hud_ui.set_is_open(true);
    }
}

fn ensure_hud_prune_timer(hud_ui: &DownloadHudWindow, history_ui: &HistoryWindow) {
    let hud_weak = hud_ui.as_weak();
    let hist_weak = history_ui.as_weak();
    HUD_PRUNE_TIMER.with(|timer| {
        timer.start(TimerMode::Repeated, Duration::from_millis(400), move || {
            let (changed, still_has_failed) = with_state(|s| {
                let changed = s.queue.prune_expired_failures(Instant::now());
                (changed, s.queue.has_failed_entries())
            });
            if changed {
                if let Some(hud) = hud_weak.upgrade() {
                    refresh_hud(&hud);
                }
                if let Some(hist) = hist_weak.upgrade() {
                    if with_state(|s| s.history_visible) {
                        refresh_history_ui(&hist);
                    }
                }
            }
            if !still_has_failed {
                HUD_PRUNE_TIMER.with(|t| t.stop());
            }
        });
    });
}

// =============================================================================
// HISTORY WINDOW
// =============================================================================

fn refresh_history_ui(history_ui: &HistoryWindow) {
    let filter = history_ui.get_active_filter();
    let query = history_ui.get_search_query().to_string();
    let (has_any, rows): (bool, Vec<HistoryItem>) = with_state(|s| {
        let has_any = !s.history.is_empty();
        let rows = filter_history(&s.history, filter, &query)
            .into_iter()
            .map(|rec| {
                let (dl, conv) = s.queue.progress_for(rec.id).unwrap_or((0.0, 0.0));
                let status_label = match rec.status {
                    HistoryStatus::Queued => "Queued".to_string(),
                    HistoryStatus::Downloading => {
                        format!("Downloading {}%", (dl * 100.0).round() as u32)
                    }
                    HistoryStatus::Converting => {
                        format!("Converting {}%", (conv * 100.0).round() as u32)
                    }
                    HistoryStatus::Completed => "Completed".to_string(),
                    HistoryStatus::Failed => "Failed".to_string(),
                    HistoryStatus::Cancelled => "Cancelled".to_string(),
                };
                let mut meta_parts = Vec::new();
                if !rec.uploader.is_empty() {
                    meta_parts.push(rec.uploader.clone());
                }
                if !rec.quality_label.is_empty() {
                    meta_parts.push(rec.quality_label.clone());
                }
                if !rec.created_at.is_empty() {
                    meta_parts.push(rec.created_at.clone());
                }
                let meta_line = meta_parts.join(" • ");

                let (has_thumbnail, thumbnail) = rec
                    .thumbnail_path
                    .as_deref()
                    .and_then(load_thumbnail_image)
                    .map(|img| (true, img))
                    .unwrap_or((false, Image::default()));

                let can_play = rec.status == HistoryStatus::Completed
                    && rec
                        .output_path
                        .as_deref()
                        .is_some_and(|p| Path::new(p).is_file());

                HistoryItem {
                    id: rec.id as i32,
                    title: rec.title.clone().into(),
                    meta_line: meta_line.into(),
                    status: rec.status.to_slint_code(),
                    status_label: status_label.into(),
                    download_progress: dl,
                    convert_progress: conv,
                    error_summary: rec.error_summary.clone().into(),
                    error_detail: rec.error_detail.clone().into(),
                    has_thumbnail,
                    thumbnail,
                    can_play,
                    is_active: rec.status.is_active(),
                }
            })
            .collect();
        (has_any, rows)
    });

    history_ui.set_has_any_records(has_any);
    history_ui.set_items(ModelRc::new(VecModel::from(rows)));
}

fn show_history_window(history_ui: &HistoryWindow, initial_filter: Option<i32>) {
    if let Some(f) = initial_filter {
        history_ui.set_active_filter(f);
    }

    let already_open =
        with_state(|s| s.history_visible) && !winutil::is_minimized(HISTORY_WINDOW_TITLE);
    if already_open {
        let cfg = with_state(|s| s.config_snapshot());
        apply_history_appearance(history_ui, &cfg);
        refresh_history_ui(history_ui);
        winutil::force_foreground(HISTORY_WINDOW_TITLE);
        history_ui.invoke_focus_window();
        return;
    }

    let (cfg, gen) = with_state(|s| {
        s.history_visibility_gen = s.history_visibility_gen.wrapping_add(1);
        (s.config_snapshot(), s.history_visibility_gen)
    });
    apply_history_appearance(history_ui, &cfg);
    refresh_history_ui(history_ui);

    let (x, y, w, h) =
        compute_centered_rect(history_ui.window().scale_factor(), HISTORY_WIDTH, HISTORY_HEIGHT);
    let raw = backdrop::capture_raw_region(x, y, w, h);
    let capture = backdrop::blur_from_raw(raw.as_ref(), cfg.blur_intensity, w, h);
    with_state(|s| s.history_raw_backdrop = raw);

    history_ui.set_backdrop_image(capture.image);
    history_ui.set_backdrop_luminance(capture.luminance);
    history_ui.set_is_open(false);
    history_ui.window().set_size(PhysicalSize::new(w, h));
    history_ui
        .window()
        .set_position(PhysicalPosition::new(x, y));

    let _ = history_ui.show();
    window_fix::install_beep_fix(HISTORY_WINDOW_TITLE);
    with_state(|s| s.history_visible = true);
    winutil::force_foreground(HISTORY_WINDOW_TITLE);

    let weak = history_ui.as_weak();
    Timer::single_shot(Duration::from_millis(16), move || {
        let Some(h_ui) = weak.upgrade() else {
            return;
        };
        if with_state(|s| s.history_visibility_gen == gen && s.history_visible) {
            h_ui.set_is_open(true);
            winutil::force_foreground(HISTORY_WINDOW_TITLE);
            h_ui.invoke_focus_window();
        }
    });
}

fn hide_history_window_animated(history_ui: &HistoryWindow) {
    let (gen, anim_ms) = with_state(|s| {
        s.history_visibility_gen = s.history_visibility_gen.wrapping_add(1);
        (
            s.history_visibility_gen,
            s.config_snapshot().animation_speed.duration_ms(),
        )
    });
    history_ui.set_is_open(false);
    if anim_ms == 0 {
        let _ = history_ui.hide();
        with_state(|s| {
            s.history_visible = false;
            s.history_raw_backdrop = None;
        });
        return;
    }

    let weak = history_ui.as_weak();
    Timer::single_shot(Duration::from_millis(anim_ms + 20), move || {
        let Some(h_ui) = weak.upgrade() else {
            return;
        };
        if with_state(|s| s.history_visibility_gen == gen) {
            let _ = h_ui.hide();
            with_state(|s| {
                s.history_visible = false;
                s.history_raw_backdrop = None;
            });
        }
    });
}

// =============================================================================
// SETTINGS WINDOW
// =============================================================================

fn sync_settings_ui(settings_ui: &SettingsWindow) {
    let cfg = with_state(|s| s.config_snapshot());
    settings_ui.set_app_version(format!("v{}", env!("CARGO_PKG_VERSION")).into());
    settings_ui.set_anim_duration(cfg.animation_speed.duration_ms() as i64);

    // General
    settings_ui.set_start_with_windows(autostart::is_enabled());
    settings_ui.set_start_minimized(cfg.start_minimized);
    settings_ui.set_hotkey_enabled(cfg.hotkey_enabled);
    settings_ui.set_sensitivity_index(cfg.sensitivity_index());
    settings_ui.set_auto_hide_on_focus_loss(cfg.auto_hide_on_focus_loss);
    settings_ui.set_auto_paste_clipboard(cfg.auto_paste_clipboard);
    settings_ui.set_play_sound_on_complete(cfg.play_sound_on_complete);
    settings_ui.set_play_error_sound(cfg.play_error_sound);
    settings_ui.set_sound_volume_index(cfg.volume_index());

    // Appearance
    settings_ui.set_theme_mode_index(cfg.theme_mode.to_index());
    settings_ui.set_blur_intensity_index(cfg.blur_intensity.to_index());
    settings_ui.set_tint_style_index(cfg.glass_tint.to_index());
    settings_ui.set_animation_speed_index(cfg.animation_speed.to_index());
    settings_ui.set_bar_position_index(cfg.bar_position.to_index());
    settings_ui.set_edge_margin_index(cfg.edge_margin_index());
    settings_ui.set_progress_delay_index(cfg.progress_delay_index());

    // Downloads
    settings_ui.set_download_directory(cfg.download_directory.into());
    settings_ui.set_default_quality_index(cfg.default_quality.to_index());
    settings_ui.set_audio_format_index(cfg.audio_format.to_index());
    settings_ui.set_video_container_index(cfg.video_container.to_index());
    settings_ui.set_filename_template_index(cfg.filename_template.to_index());
    settings_ui.set_custom_filename_template(cfg.custom_filename_template.into());
    settings_ui.set_quick_download(cfg.quick_download);
    settings_ui.set_auto_convert_gif(cfg.auto_convert_gif);
    settings_ui.set_embed_metadata(cfg.embed_metadata);
    settings_ui.set_embed_subtitles(cfg.embed_subtitles);
    settings_ui.set_browser_cookies_index(cfg.browser_cookies.to_index());
    settings_ui.set_max_concurrent_index(cfg.max_concurrent.to_index());

    // System
    settings_ui.set_speed_limit_index(cfg.speed_limit.to_index());
    settings_ui.set_extra_ytdlp_args(cfg.advanced_args.into());
    settings_ui.set_confirm_reset_armed(false);
}

fn show_settings_window(settings_ui: &SettingsWindow, rt: &Handle) {
    let already_open =
        with_state(|s| s.settings_visible) && !winutil::is_minimized(SETTINGS_WINDOW_TITLE);
    if already_open {
        sync_settings_ui(settings_ui);
        winutil::force_foreground(SETTINGS_WINDOW_TITLE);
        settings_ui.invoke_focus_window();
        return;
    }

    sync_settings_ui(settings_ui);

    let (blur_intensity, gen) = with_state(|s| {
        s.settings_visibility_gen = s.settings_visibility_gen.wrapping_add(1);
        (
            s.config_snapshot().blur_intensity,
            s.settings_visibility_gen,
        )
    });
    let (x, y, w, h) = compute_centered_rect(
        settings_ui.window().scale_factor(),
        SETTINGS_WIDTH,
        SETTINGS_HEIGHT,
    );

    let raw = backdrop::capture_raw_region(x, y, w, h);
    let capture = backdrop::blur_from_raw(raw.as_ref(), blur_intensity, w, h);
    with_state(|s| s.settings_raw_backdrop = raw);

    settings_ui.set_backdrop_image(capture.image);
    settings_ui.set_backdrop_luminance(capture.luminance);
    settings_ui.set_is_open(false);
    settings_ui.window().set_size(PhysicalSize::new(w, h));
    settings_ui
        .window()
        .set_position(PhysicalPosition::new(x, y));

    let _ = settings_ui.show();
    window_fix::install_beep_fix(SETTINGS_WINDOW_TITLE);
    with_state(|s| s.settings_visible = true);
    winutil::force_foreground(SETTINGS_WINDOW_TITLE);

    let weak = settings_ui.as_weak();
    Timer::single_shot(Duration::from_millis(16), move || {
        let Some(s_ui) = weak.upgrade() else {
            return;
        };
        if with_state(|s| s.settings_visibility_gen == gen && s.settings_visible) {
            s_ui.set_is_open(true);
            winutil::force_foreground(SETTINGS_WINDOW_TITLE);
            s_ui.invoke_focus_window();
        }
    });

    refresh_core_tools(settings_ui, rt);
}

fn hide_settings_window_animated(settings_ui: &SettingsWindow) {
    let (gen, anim_ms) = with_state(|s| {
        s.settings_visibility_gen = s.settings_visibility_gen.wrapping_add(1);
        (
            s.settings_visibility_gen,
            s.config_snapshot().animation_speed.duration_ms(),
        )
    });

    settings_ui.set_is_open(false);
    if anim_ms == 0 {
        let _ = settings_ui.hide();
        with_state(|s| {
            s.settings_visible = false;
            s.settings_raw_backdrop = None;
        });
        return;
    }

    let weak = settings_ui.as_weak();
    Timer::single_shot(Duration::from_millis(anim_ms + 20), move || {
        let Some(s_ui) = weak.upgrade() else {
            return;
        };
        if with_state(|s| s.settings_visibility_gen == gen) {
            let _ = s_ui.hide();
            with_state(|s| {
                s.settings_visible = false;
                s.settings_raw_backdrop = None;
            });
        }
    });
}

fn refresh_core_tools(settings_ui: &SettingsWindow, rt: &Handle) {
    let checking = vec![
        ToolStatusItem {
            name: "yt-dlp".into(),
            installed: false,
            version: "Checking...".into(),
            path: "".into(),
        },
        ToolStatusItem {
            name: "ffmpeg".into(),
            installed: false,
            version: "Checking...".into(),
            path: "".into(),
        },
        ToolStatusItem {
            name: "deno".into(),
            installed: false,
            version: "Checking...".into(),
            path: "".into(),
        },
    ];
    settings_ui.set_core_tools(ModelRc::new(VecModel::from(checking)));

    let weak = settings_ui.as_weak();
    rt.spawn(async move {
        let tools = downloader::inspect_core_tools().await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let items: Vec<ToolStatusItem> = tools
                .into_iter()
                .map(|t| ToolStatusItem {
                    name: t.name.into(),
                    installed: t.installed,
                    version: t.version.into(),
                    path: t.path.into(),
                })
                .collect();
            ui.set_core_tools(ModelRc::new(VecModel::from(items)));
        });
    });
}

// =============================================================================
// LINK ANALYSIS & CONCURRENT DOWNLOAD EXECUTION
// =============================================================================

fn start_link_analysis(
    ui: &AppWindow,
    hud_ui: &DownloadHudWindow,
    history_ui: &HistoryWindow,
    rt: &Handle,
    raw_link: SharedString,
) {
    let url = raw_link.trim().to_string();
    if url.is_empty() {
        ui.set_has_error(true);
        ui.set_error_summary("Please paste a valid link".into());
        ui.set_error_detail("Paste a YouTube, X, Instagram, TikTok, or direct URL.".into());
        ui.invoke_focus_input();
        return;
    }

    let (generation, config) = with_state(|s| {
        s.probe_generation = s.probe_generation.wrapping_add(1);
        s.last_submitted_url = url.clone();
        s.last_error = None;
        s.phase = Phase::Analyzing;
        s.selection = None;
        (s.probe_generation, s.config_snapshot())
    });

    ui.set_has_error(false);
    ui.set_error_summary(SharedString::new());
    ui.set_error_detail(SharedString::new());
    ui.set_phase(AppPhase::Analyzing);

    let weak = ui.as_weak();
    let hud_weak = hud_ui.as_weak();
    let hist_weak = history_ui.as_weak();
    let rt_for_quick = rt.clone();
    rt.spawn(async move {
        let result = downloader::probe_link(url, config).await;
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let still_current =
                with_state(|s| s.probe_generation == generation && s.phase == Phase::Analyzing);
            if !still_current {
                return;
            }

            match result {
                Ok(probe) => {
                    let quick_download = with_state(|s| s.config_snapshot().quick_download);
                    let has_formats = !probe.selection.formats.is_empty();
                    let media_line = probe.selection.media_line.clone();
                    let items: Vec<FormatItem> = probe
                        .selection
                        .formats
                        .iter()
                        .map(|f| FormatItem {
                            label: f.label.clone().into(),
                            is_default: f.is_default,
                            is_audio_only: f.is_audio_only,
                        })
                        .collect();

                    with_state(|s| {
                        s.selection = Some(probe.selection);
                        s.phase = Phase::Selecting;
                    });

                    if let Some(buf) = probe.thumbnail {
                        ui.set_media_thumbnail(Image::from_rgba8(buf));
                        ui.set_has_thumbnail(true);
                    } else {
                        ui.set_has_thumbnail(false);
                    }
                    ui.set_media_info_line(media_line.into());
                    ui.set_format_items(ModelRc::new(VecModel::from(items)));
                    ui.set_selected_index(0);

                    if quick_download && has_formats {
                        if let (Some(hud), Some(hist)) = (hud_weak.upgrade(), hist_weak.upgrade()) {
                            enqueue_selected_format(&ui, &hud, &hist, &rt_for_quick, 0);
                        }
                    } else {
                        ui.set_phase(AppPhase::Selecting);
                        ui.invoke_focus_scope();
                    }
                }
                Err(parsed) => {
                    let (play_err, vol) = with_state(|s| {
                        s.reset_to_idle();
                        s.last_error = Some(parsed.clone());
                        let cfg = s.config_snapshot();
                        (cfg.play_error_sound, cfg.sound_volume)
                    });
                    audio::play_error_sound(play_err, vol);
                    ui.set_has_error(true);
                    ui.set_error_summary(parsed.summary.into());
                    ui.set_error_detail(parsed.detail.into());
                    ui.set_phase(AppPhase::Idle);
                    ui.invoke_focus_input();
                }
            }
        });
    });
}

fn enqueue_selected_format(
    ui: &AppWindow,
    hud_ui: &DownloadHudWindow,
    history_ui: &HistoryWindow,
    rt: &Handle,
    index: i32,
) {
    let Ok(idx) = usize::try_from(index) else {
        return;
    };

    let enqueued = with_state(|s| {
        if s.phase != Phase::Selecting {
            return false;
        }
        let Some(selection) = s.selection.clone() else {
            return false;
        };
        let Some(choice) = selection.formats.get(idx).cloned() else {
            return false;
        };

        let job_id = s.queue.allocate_id();
        let thumb_path = selection
            .thumbnail
            .as_ref()
            .and_then(|buf| save_thumbnail_cache(job_id, buf));
        let clean_quality = choice
            .label
            .replace(" (default)", "")
            .trim()
            .to_string();

        s.queue.enqueue(
            job_id,
            selection.url.clone(),
            selection.title.clone(),
            choice.option.clone(),
            selection.is_direct_file,
            selection.is_gif,
            selection.source_fps,
            selection.duration_secs,
        );

        s.history.push(HistoryRecord {
            id: job_id,
            url: selection.url,
            title: selection.title,
            uploader: selection.uploader,
            quality_label: clean_quality,
            option_args: choice.option.args,
            is_direct_file: selection.is_direct_file,
            is_gif: selection.is_gif,
            source_fps: selection.source_fps,
            duration_secs: selection.duration_secs,
            thumbnail_path: thumb_path,
            output_path: None,
            status: HistoryStatus::Queued,
            error_summary: String::new(),
            error_detail: String::new(),
            created_at: current_local_timestamp(),
        });
        save_history(&s.history);
        true
    });

    if !enqueued {
        return;
    }

    // Clear input and smoothly dismiss Quick Bar so user can immediately summon
    // it again above the HUD for additional downloads.
    ui.set_link_text(SharedString::new());
    hide_overlay_animated(ui);

    pump_download_queue(hud_ui, history_ui, rt);
}

fn pump_download_queue(hud_ui: &DownloadHudWindow, history_ui: &HistoryWindow, rt: &Handle) {
    let (to_start, shared_config) = with_state(|s| {
        let limit = s.config_snapshot().max_concurrent.limit();
        let started = s.queue.start_queued_jobs(limit);
        for (job, _) in &started {
            if let Some(rec) = s.history.iter_mut().find(|r| r.id == job.id) {
                rec.status = HistoryStatus::Downloading;
            }
        }
        if !started.is_empty() {
            save_history(&s.history);
        }
        (started, Arc::clone(&s.config))
    });

    refresh_hud(hud_ui);
    if with_state(|s| s.history_visible) {
        refresh_history_ui(history_ui);
    }

    for (job, receiver) in to_start {
        let job_id = job.id;
        let cfg = shared_config.read().unwrap().clone();
        let hud_weak = hud_ui.as_weak();
        let hist_weak = history_ui.as_weak();
        let hud_prog = hud_weak.clone();
        let hist_prog = hist_weak.clone();
        let rt_next = rt.clone();
        let shared_cfg = Arc::clone(&shared_config);

        rt.spawn(async move {
            let result = downloader::run_download_job(job, cfg, receiver, move |update| {
                let hw = hud_prog.clone();
                let histw = hist_prog.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let status_changed = with_state(|s| {
                        let new_status = s.queue.update_progress(
                            job_id,
                            update.download_progress,
                            update.convert_progress,
                        );
                        if let Some(rec) = s.history.iter_mut().find(|r| r.id == job_id) {
                            let target = match new_status {
                                Some(JobStatus::Converting) => HistoryStatus::Converting,
                                _ => HistoryStatus::Downloading,
                            };
                            if rec.status != target {
                                rec.status = target;
                                return true;
                            }
                        }
                        false
                    });
                    if status_changed {
                        with_state(|s| save_history(&s.history));
                    }
                    if let Some(hud) = hw.upgrade() {
                        refresh_hud(&hud);
                    }
                    if let Some(hist) = histw.upgrade() {
                        if with_state(|s| s.history_visible) {
                            refresh_history_ui(&hist);
                        }
                    }
                });
            })
            .await;

            match result {
                Ok(saved_path) => {
                    let (play_sound, volume, delay_ms) = {
                        let c = shared_cfg.read().unwrap();
                        (
                            c.play_sound_on_complete,
                            c.sound_volume,
                            c.hide_progress_delay_ms as u64,
                        )
                    };
                    audio::play_completion_chime(play_sound, volume);
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;

                    let _ = slint::invoke_from_event_loop(move || {
                        with_state(|s| {
                            s.queue.mark_completed(job_id);
                            if let Some(rec) = s.history.iter_mut().find(|r| r.id == job_id) {
                                rec.status = HistoryStatus::Completed;
                                if saved_path
                                    .extension()
                                    .is_some_and(|e| e.eq_ignore_ascii_case("gif"))
                                {
                                    rec.quality_label = "GIF".to_string();
                                }
                                rec.output_path = Some(saved_path.to_string_lossy().into_owned());
                                rec.error_summary.clear();
                                rec.error_detail.clear();
                            }
                            save_history(&s.history);
                        });
                        if let (Some(hud), Some(hist)) = (hud_weak.upgrade(), hist_weak.upgrade()) {
                            pump_download_queue(&hud, &hist, &rt_next);
                        }
                    });
                }
                Err(parsed) => {
                    let (play_err, volume) = {
                        let c = shared_cfg.read().unwrap();
                        (c.play_error_sound, c.sound_volume)
                    };
                    let is_cancelled = parsed.summary == "Download cancelled";
                    if !is_cancelled {
                        audio::play_error_sound(play_err, volume);
                    }

                    let _ = slint::invoke_from_event_loop(move || {
                        with_state(|s| {
                            if is_cancelled {
                                s.queue.mark_completed(job_id);
                            } else {
                                s.queue.mark_failed(
                                    job_id,
                                    parsed.summary.clone(),
                                    HUD_FAILURE_DISPLAY_DURATION,
                                );
                            }
                            if let Some(rec) = s.history.iter_mut().find(|r| r.id == job_id) {
                                if is_cancelled {
                                    rec.status = HistoryStatus::Cancelled;
                                    rec.error_summary = "Cancelled by user".into();
                                    rec.error_detail.clear();
                                } else {
                                    rec.status = HistoryStatus::Failed;
                                    rec.error_summary = parsed.summary;
                                    rec.error_detail = parsed.detail;
                                }
                            }
                            save_history(&s.history);
                        });
                        if let (Some(hud), Some(hist)) = (hud_weak.upgrade(), hist_weak.upgrade()) {
                            if !is_cancelled {
                                ensure_hud_prune_timer(&hud, &hist);
                            }
                            pump_download_queue(&hud, &hist, &rt_next);
                        }
                    });
                }
            }
        });
    }
}

fn retry_history_record(
    record_id: u64,
    hud_ui: &DownloadHudWindow,
    history_ui: &HistoryWindow,
    rt: &Handle,
) {
    let re_queued = with_state(|s| {
        let Some(rec) = s.history.iter().find(|r| r.id == record_id).cloned() else {
            return false;
        };
        let new_id = s.queue.allocate_id();
        let option = QualityOption {
            label: rec.quality_label.clone(),
            args: rec.option_args.clone(),
        };
        s.queue.enqueue(
            new_id,
            rec.url.clone(),
            rec.title.clone(),
            option,
            rec.is_direct_file,
            rec.is_gif,
            rec.source_fps,
            rec.duration_secs,
        );
        s.history.push(HistoryRecord {
            id: new_id,
            url: rec.url,
            title: rec.title,
            uploader: rec.uploader,
            quality_label: rec.quality_label,
            option_args: rec.option_args,
            is_direct_file: rec.is_direct_file,
            is_gif: rec.is_gif,
            source_fps: rec.source_fps,
            duration_secs: rec.duration_secs,
            thumbnail_path: rec.thumbnail_path,
            output_path: None,
            status: HistoryStatus::Queued,
            error_summary: String::new(),
            error_detail: String::new(),
            created_at: current_local_timestamp(),
        });
        save_history(&s.history);
        true
    });

    if re_queued {
        pump_download_queue(hud_ui, history_ui, rt);
    }
}

fn cancel_download_job(
    job_id: u64,
    hud_ui: &DownloadHudWindow,
    history_ui: &HistoryWindow,
    rt: &Handle,
) {
    let out_dir = with_state(|s| {
        s.queue.cancel(job_id);
        if let Some(rec) = s.history.iter_mut().find(|r| r.id == job_id) {
            rec.status = HistoryStatus::Cancelled;
            rec.error_summary = "Cancelled by user".into();
            rec.error_detail.clear();
        }
        save_history(&s.history);
        s.config_snapshot().download_dir_path()
    });
    // Clean up any partial staging directory left on disk asynchronously
    rt.spawn(async move {
        let _ = cleanup_ytdlp_job(&out_dir, job_id).await;
    });
    pump_download_queue(hud_ui, history_ui, rt);
}

// =============================================================================
// MAIN ENTRY POINT
// =============================================================================

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(_instance_guard) = acquire_single_instance()? else {
        return Ok(());
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()?;
    let handle = rt.handle().clone();

    let initial_config = load_config();
    let initial_history = load_history();
    let start_minimized = initial_config.start_minimized;
    let hotkey_enabled_flag = Arc::new(AtomicBool::new(initial_config.hotkey_enabled));
    let double_tap_window_ms = Arc::new(AtomicU32::new(initial_config.double_alt_sensitivity_ms));
    let shared_config: SharedConfig = Arc::new(RwLock::new(initial_config));
    with_state(|s| *s = AppState::new(Arc::clone(&shared_config), initial_history));

    let ui = AppWindow::new()?;
    let hud_ui = DownloadHudWindow::new()?;
    let history_ui = HistoryWindow::new()?;
    let settings_ui = SettingsWindow::new()?;
    let tray = DownloadTray::new()?;

    // Apply initial Dark / Light / System theme across all 4 windows
    let initial_is_light = with_state(|s| s.config_snapshot().theme_mode.is_light());
    apply_theme_to_all(&ui, &hud_ui, &history_ui, &settings_ui, initial_is_light);

    // Keep background app alive when secondary windows receive OS close requests
    settings_ui.window().on_close_requested(|| {
        with_state(|s| {
            s.settings_visible = false;
            s.settings_raw_backdrop = None;
        });
        CloseRequestResponse::HideWindow
    });
    history_ui.window().on_close_requested(|| {
        with_state(|s| {
            s.history_visible = false;
            s.history_raw_backdrop = None;
        });
        CloseRequestResponse::HideWindow
    });
    hud_ui
        .window()
        .on_close_requested(|| CloseRequestResponse::HideWindow);

    // =========================================================================
    // Main Quick Bar (AppWindow) Callbacks
    // =========================================================================
    {
        let weak = ui.as_weak();
        let hud_w = hud_ui.as_weak();
        let hist_w = history_ui.as_weak();
        let rt_handle = handle.clone();
        ui.on_submit_link(move |link| {
            if let (Some(ui), Some(hud), Some(hist)) =
                (weak.upgrade(), hud_w.upgrade(), hist_w.upgrade())
            {
                start_link_analysis(&ui, &hud, &hist, &rt_handle, link);
            }
        });
    }

    {
        let weak = ui.as_weak();
        let hud_w = hud_ui.as_weak();
        let hist_w = history_ui.as_weak();
        let rt_handle = handle.clone();
        ui.on_select_format(move |idx| {
            if let (Some(ui), Some(hud), Some(hist)) =
                (weak.upgrade(), hud_w.upgrade(), hist_w.upgrade())
            {
                enqueue_selected_format(&ui, &hud, &hist, &rt_handle, idx);
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_cancel_selection(move || {
            if let Some(ui) = weak.upgrade() {
                with_state(|s| s.reset_to_idle());
                ui.set_phase(AppPhase::Idle);
                ui.set_format_items(ModelRc::default());
                ui.set_has_thumbnail(false);
                ui.invoke_focus_input();
            }
        });
    }

    {
        let weak = ui.as_weak();
        let hud_w = hud_ui.as_weak();
        let hist_w = history_ui.as_weak();
        let rt_handle = handle.clone();
        ui.on_retry_error(move || {
            if let (Some(ui), Some(hud), Some(hist)) =
                (weak.upgrade(), hud_w.upgrade(), hist_w.upgrade())
            {
                let url = with_state(|s| s.last_submitted_url.clone());
                if !url.is_empty() {
                    ui.set_link_text(url.clone().into());
                    start_link_analysis(&ui, &hud, &hist, &rt_handle, url.into());
                }
            }
        });
    }

    {
        ui.on_copy_error(move || {
            if let Some(err) = with_state(|s| s.last_error.clone()) {
                copy_to_clipboard(&format!("{}\n{}", err.summary, err.detail));
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_dismiss_error(move || {
            with_state(|s| s.last_error = None);
            if let Some(ui) = weak.upgrade() {
                ui.set_has_error(false);
                ui.set_error_summary(SharedString::new());
                ui.set_error_detail(SharedString::new());
                ui.invoke_focus_input();
            }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_dismissed(move || {
            if let Some(ui) = weak.upgrade() {
                hide_overlay_animated(&ui);
            }
        });
    }

    // =========================================================================
    // DownloadHudWindow Callbacks
    // =========================================================================
    {
        let hist_w = history_ui.as_weak();
        hud_ui.on_open_active_history(move || {
            if let Some(hist) = hist_w.upgrade() {
                show_history_window(&hist, Some(1)); // Active filter
            }
        });
    }

    {
        let hud_w = hud_ui.as_weak();
        let hist_w = history_ui.as_weak();
        let rt_handle = handle.clone();
        hud_ui.on_cancel_job(move |id| {
            if let (Some(hud), Some(hist)) = (hud_w.upgrade(), hist_w.upgrade()) {
                cancel_download_job(id as u64, &hud, &hist, &rt_handle);
            }
        });
    }

    // =========================================================================
    // HistoryWindow Callbacks
    // =========================================================================
    {
        let hist_w = history_ui.as_weak();
        history_ui.on_close_requested(move || {
            if let Some(hist) = hist_w.upgrade() {
                hide_history_window_animated(&hist);
            }
        });
    }

    {
        let hist_w = history_ui.as_weak();
        history_ui.on_filter_changed(move |_| {
            if let Some(hist) = hist_w.upgrade() {
                refresh_history_ui(&hist);
            }
        });
    }

    {
        let hist_w = history_ui.as_weak();
        history_ui.on_search_query_changed(move |_| {
            if let Some(hist) = hist_w.upgrade() {
                refresh_history_ui(&hist);
            }
        });
    }

    {
        let hist_w = history_ui.as_weak();
        history_ui.on_clear_finished_clicked(move || {
            with_state(|s| {
                s.history.retain(|r| r.status.is_active());
                save_history(&s.history);
                cleanup_unused_thumbnails(&s.history);
            });
            if let Some(hist) = hist_w.upgrade() {
                refresh_history_ui(&hist);
            }
        });
    }

    {
        history_ui.on_play_clicked(move |id| {
            let path = with_state(|s| {
                s.history
                    .iter()
                    .find(|r| r.id == id as u64)
                    .and_then(|r| r.output_path.clone())
                    .map(PathBuf::from)
            });
            if let Some(p) = path {
                winutil::open_file_default(&p);
            }
        });
    }

    {
        history_ui.on_open_folder_clicked(move |id| {
            let (file_path, fallback_dir) = with_state(|s| {
                let fp = s
                    .history
                    .iter()
                    .find(|r| r.id == id as u64)
                    .and_then(|r| r.output_path.clone())
                    .map(PathBuf::from);
                (fp, s.config_snapshot().download_dir_path())
            });
            winutil::open_in_explorer_select(file_path.as_deref(), &fallback_dir);
        });
    }

    {
        let hud_w = hud_ui.as_weak();
        let hist_w = history_ui.as_weak();
        let rt_handle = handle.clone();
        history_ui.on_cancel_clicked(move |id| {
            if let (Some(hud), Some(hist)) = (hud_w.upgrade(), hist_w.upgrade()) {
                cancel_download_job(id as u64, &hud, &hist, &rt_handle);
            }
        });
    }

    {
        let hud_w = hud_ui.as_weak();
        let hist_w = history_ui.as_weak();
        let rt_handle = handle.clone();
        history_ui.on_retry_clicked(move |id| {
            if let (Some(hud), Some(hist)) = (hud_w.upgrade(), hist_w.upgrade()) {
                retry_history_record(id as u64, &hud, &hist, &rt_handle);
            }
        });
    }

    {
        history_ui.on_copy_error_clicked(move |id| {
            let err_text = with_state(|s| {
                s.history.iter().find(|r| r.id == id as u64).map(|r| {
                    if r.error_detail.is_empty() {
                        r.error_summary.clone()
                    } else {
                        format!("{}\n{}", r.error_summary, r.error_detail)
                    }
                })
            });
            if let Some(t) = err_text {
                copy_to_clipboard(&t);
            }
        });
    }

    // =========================================================================
    // SettingsWindow Callbacks (Instant Auto-Save)
    // =========================================================================
    {
        let weak = settings_ui.as_weak();
        settings_ui.on_close_requested(move || {
            if let Some(s_ui) = weak.upgrade() {
                hide_settings_window_animated(&s_ui);
            }
        });
    }

    // --- General Tab ---
    {
        let weak = settings_ui.as_weak();
        settings_ui.on_autostart_toggled(move |enabled| {
            if autostart::set_enabled(enabled).is_err() {
                if let Some(s_ui) = weak.upgrade() {
                    s_ui.set_start_with_windows(autostart::is_enabled());
                }
            }
        });
    }

    {
        settings_ui.on_start_minimized_toggled(move |enabled| {
            with_state(|s| {
                s.update_config(|c| c.start_minimized = enabled);
            });
        });
    }

    {
        let hk_flag = Arc::clone(&hotkey_enabled_flag);
        settings_ui.on_hotkey_toggled(move |enabled| {
            hk_flag.store(enabled, Ordering::Release);
            with_state(|s| {
                s.update_config(|c| c.hotkey_enabled = enabled);
            });
        });
    }

    {
        let tap_ms = Arc::clone(&double_tap_window_ms);
        settings_ui.on_sensitivity_changed(move |idx| {
            let ms = AppConfig::sensitivity_from_index(idx);
            tap_ms.store(ms, Ordering::Relaxed);
            with_state(|s| {
                s.update_config(|c| c.double_alt_sensitivity_ms = ms);
            });
        });
    }

    {
        settings_ui.on_auto_hide_toggled(move |enabled| {
            with_state(|s| {
                s.update_config(|c| c.auto_hide_on_focus_loss = enabled);
            });
        });
    }

    {
        settings_ui.on_auto_paste_toggled(move |enabled| {
            with_state(|s| {
                s.update_config(|c| c.auto_paste_clipboard = enabled);
            });
        });
    }

    {
        settings_ui.on_sound_toggled(move |enabled| {
            with_state(|s| {
                s.update_config(|c| c.play_sound_on_complete = enabled);
            });
        });
    }

    {
        settings_ui.on_error_sound_toggled(move |enabled| {
            with_state(|s| {
                s.update_config(|c| c.play_error_sound = enabled);
            });
        });
    }

    {
        settings_ui.on_sound_volume_changed(move |idx| {
            let vol = AppConfig::volume_from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.sound_volume = vol);
            });
        });
    }

    {
        settings_ui.on_test_sound_clicked(move || {
            let vol = with_state(|s| s.config_snapshot().sound_volume);
            audio::play_completion_chime(true, vol);
        });
    }

    {
        settings_ui.on_test_error_sound_clicked(move || {
            let vol = with_state(|s| s.config_snapshot().sound_volume);
            audio::play_error_sound(true, vol);
        });
    }

    // --- Appearance Tab ---
    {
        let bar_weak = ui.as_weak();
        let hud_weak = hud_ui.as_weak();
        let hist_weak = history_ui.as_weak();
        let s_weak = settings_ui.as_weak();
        settings_ui.on_theme_mode_changed(move |idx| {
            let mode = ThemeMode::from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.theme_mode = mode);
            });
            let is_light = mode.is_light();
            if let (Some(bar), Some(hud), Some(hist), Some(sett)) = (
                bar_weak.upgrade(),
                hud_weak.upgrade(),
                hist_weak.upgrade(),
                s_weak.upgrade(),
            ) {
                apply_theme_to_all(&bar, &hud, &hist, &sett, is_light);
            }
        });
    }

    {
        let s_weak = settings_ui.as_weak();
        let bar_weak = ui.as_weak();
        let hist_weak = history_ui.as_weak();
        settings_ui.on_blur_intensity_changed(move |idx| {
            let intensity = BlurIntensity::from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.blur_intensity = intensity);
            });
            if let Some(bar_ui) = bar_weak.upgrade() {
                bar_ui.set_blur_enabled(intensity != BlurIntensity::Off);
            }
            if let Some(h_ui) = hist_weak.upgrade() {
                h_ui.set_blur_enabled(intensity != BlurIntensity::Off);
                let (_, _, w, h) = compute_centered_rect(
                    h_ui.window().scale_factor(),
                    HISTORY_WIDTH,
                    HISTORY_HEIGHT,
                );
                let capture = with_state(|s| {
                    backdrop::blur_from_raw(s.history_raw_backdrop.as_ref(), intensity, w, h)
                });
                h_ui.set_backdrop_image(capture.image);
                h_ui.set_backdrop_luminance(capture.luminance);
            }
            if let Some(s_ui) = s_weak.upgrade() {
                let (_, _, w, h) = compute_centered_rect(
                    s_ui.window().scale_factor(),
                    SETTINGS_WIDTH,
                    SETTINGS_HEIGHT,
                );
                let capture = with_state(|s| {
                    backdrop::blur_from_raw(s.settings_raw_backdrop.as_ref(), intensity, w, h)
                });
                s_ui.set_backdrop_image(capture.image);
                s_ui.set_backdrop_luminance(capture.luminance);
            }
        });
    }

    {
        let bar_weak = ui.as_weak();
        let hist_weak = history_ui.as_weak();
        settings_ui.on_tint_style_changed(move |idx| {
            let tint = GlassTint::from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.glass_tint = tint);
            });
            if let Some(bar_ui) = bar_weak.upgrade() {
                bar_ui.set_tint_style(tint.to_index());
            }
            if let Some(h_ui) = hist_weak.upgrade() {
                h_ui.set_tint_style_index(tint.to_index());
            }
        });
    }

    {
        let s_weak = settings_ui.as_weak();
        let bar_weak = ui.as_weak();
        let hist_weak = history_ui.as_weak();
        settings_ui.on_animation_speed_changed(move |idx| {
            let speed = AnimationSpeed::from_index(idx);
            let ms = speed.duration_ms() as i64;
            with_state(|s| {
                s.update_config(|c| c.animation_speed = speed);
            });
            if let Some(bar_ui) = bar_weak.upgrade() {
                bar_ui.set_anim_duration(ms);
            }
            if let Some(h_ui) = hist_weak.upgrade() {
                h_ui.set_anim_duration(ms);
            }
            if let Some(s_ui) = s_weak.upgrade() {
                s_ui.set_anim_duration(ms);
            }
        });
    }

    {
        settings_ui.on_bar_position_changed(move |idx| {
            let pos = BarPosition::from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.bar_position = pos);
            });
        });
    }

    {
        let hud_w = hud_ui.as_weak();
        settings_ui.on_edge_margin_changed(move |idx| {
            let margin = AppConfig::edge_margin_from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.edge_margin_px = margin);
            });
            if let Some(hud) = hud_w.upgrade() {
                if with_state(|s| s.hud_visible) {
                    refresh_hud(&hud);
                }
            }
        });
    }

    {
        settings_ui.on_progress_delay_changed(move |idx| {
            let delay = AppConfig::progress_delay_from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.hide_progress_delay_ms = delay);
            });
        });
    }

    // --- Downloads Tab ---
    {
        let s_weak = settings_ui.as_weak();
        settings_ui.on_browse_folder_clicked(move || {
            let current_dir = with_state(|s| s.config_snapshot().download_dir_path());
            let weak_cb = s_weak.clone();
            let _ = std::thread::Builder::new()
                .name("alt2-folder-dialog".into())
                .spawn(move || {
                    let mut dialog = rfd::FileDialog::new().set_title("Choose Download Folder");
                    if current_dir.is_dir() {
                        dialog = dialog.set_directory(&current_dir);
                    }
                    if let Some(picked) = dialog.pick_folder() {
                        let picked_str = picked.to_string_lossy().into_owned();
                        let _ = slint::invoke_from_event_loop(move || {
                            with_state(|s| {
                                s.update_config(|c| c.download_directory = picked_str.clone());
                            });
                            if let Some(s_ui) = weak_cb.upgrade() {
                                s_ui.set_download_directory(picked_str.into());
                                winutil::force_foreground(SETTINGS_WINDOW_TITLE);
                            }
                        });
                    }
                });
        });
    }

    {
        settings_ui.on_default_quality_changed(move |idx| {
            let quality = DefaultQuality::from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.default_quality = quality);
            });
        });
    }

    {
        settings_ui.on_audio_format_changed(move |idx| {
            let fmt = AudioFormat::from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.audio_format = fmt);
            });
        });
    }

    {
        settings_ui.on_video_container_changed(move |idx| {
            let container = VideoContainer::from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.video_container = container);
            });
        });
    }

    {
        settings_ui.on_filename_template_changed(move |idx| {
            let template = FilenameTemplate::from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.filename_template = template);
            });
        });
    }

    {
        settings_ui.on_custom_template_edited(move |text| {
            let val = text.to_string();
            with_state(|s| {
                s.update_config(|c| c.custom_filename_template = val);
            });
        });
    }

    {
        settings_ui.on_quick_download_toggled(move |enabled| {
            with_state(|s| {
                s.update_config(|c| c.quick_download = enabled);
            });
        });
    }

    {
        settings_ui.on_auto_convert_gif_toggled(move |enabled| {
            with_state(|s| {
                s.update_config(|c| c.auto_convert_gif = enabled);
            });
        });
    }

    {
        settings_ui.on_embed_metadata_toggled(move |enabled| {
            with_state(|s| {
                s.update_config(|c| c.embed_metadata = enabled);
            });
        });
    }

    {
        settings_ui.on_embed_subtitles_toggled(move |enabled| {
            with_state(|s| {
                s.update_config(|c| c.embed_subtitles = enabled);
            });
        });
    }

    {
        settings_ui.on_browser_cookies_changed(move |idx| {
            let cookies = BrowserCookies::from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.browser_cookies = cookies);
            });
        });
    }

    {
        let hud_w = hud_ui.as_weak();
        let hist_w = history_ui.as_weak();
        let rt_handle = handle.clone();
        settings_ui.on_max_concurrent_changed(move |idx| {
            let mc = MaxConcurrent::from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.max_concurrent = mc);
            });
            if let (Some(hud), Some(hist)) = (hud_w.upgrade(), hist_w.upgrade()) {
                pump_download_queue(&hud, &hist, &rt_handle);
            }
        });
    }

    // --- System Tab ---
    {
        let s_weak = settings_ui.as_weak();
        let rt_handle = handle.clone();
        settings_ui.on_refresh_tools_clicked(move || {
            if let Some(s_ui) = s_weak.upgrade() {
                refresh_core_tools(&s_ui, &rt_handle);
            }
        });
    }

    {
        let s_weak = settings_ui.as_weak();
        let rt_handle = handle.clone();
        settings_ui.on_update_ytdlp_clicked(move || {
            let Some(s_ui) = s_weak.upgrade() else {
                return;
            };
            if s_ui.get_ytdlp_updating() {
                return;
            }
            s_ui.set_ytdlp_updating(true);
            s_ui.set_ytdlp_update_status("Updating yt-dlp...".into());

            let weak_cb = s_weak.clone();
            let rt_refresh = rt_handle.clone();
            rt_handle.spawn(async move {
                let res = downloader::update_ytdlp().await;
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(s_ui) = weak_cb.upgrade() else {
                        return;
                    };
                    s_ui.set_ytdlp_updating(false);
                    match res {
                        Ok(msg) => {
                            s_ui.set_ytdlp_update_status(msg.into());
                            refresh_core_tools(&s_ui, &rt_refresh);
                        }
                        Err(err) => {
                            s_ui.set_ytdlp_update_status(err.into());
                        }
                    }
                });
            });
        });
    }

    {
        settings_ui.on_speed_limit_changed(move |idx| {
            let limit = SpeedLimit::from_index(idx);
            with_state(|s| {
                s.update_config(|c| c.speed_limit = limit);
            });
        });
    }

    {
        settings_ui.on_extra_args_edited(move |text| {
            let val = text.to_string();
            with_state(|s| {
                s.update_config(|c| c.advanced_args = val);
            });
        });
    }

    {
        settings_ui.on_open_downloads_folder(move || {
            let dir = with_state(|s| s.config_snapshot().download_dir_path());
            open_folder_in_explorer(&dir);
        });
    }

    {
        settings_ui.on_open_config_folder(move || {
            let dir = config_dir_path();
            open_folder_in_explorer(&dir);
        });
    }

    {
        let s_weak = settings_ui.as_weak();
        let bar_weak = ui.as_weak();
        let hud_weak = hud_ui.as_weak();
        let hist_weak = history_ui.as_weak();
        let hk_flag = Arc::clone(&hotkey_enabled_flag);
        let tap_ms = Arc::clone(&double_tap_window_ms);
        settings_ui.on_reset_defaults_confirmed(move || {
            let defaults = with_state(|s| s.update_config(|c| *c = AppConfig::default()));
            hk_flag.store(defaults.hotkey_enabled, Ordering::Release);
            tap_ms.store(defaults.double_alt_sensitivity_ms, Ordering::Relaxed);
            if let (Some(bar), Some(hud), Some(hist), Some(sett)) = (
                bar_weak.upgrade(),
                hud_weak.upgrade(),
                hist_weak.upgrade(),
                s_weak.upgrade(),
            ) {
                apply_theme_to_all(&bar, &hud, &hist, &sett, defaults.theme_mode.is_light());
                apply_bar_appearance(&bar, &defaults);
                apply_history_appearance(&hist, &defaults);
                sync_settings_ui(&sett);
                let (_, _, w, h) = compute_centered_rect(
                    sett.window().scale_factor(),
                    SETTINGS_WIDTH,
                    SETTINGS_HEIGHT,
                );
                let capture = with_state(|s| {
                    backdrop::blur_from_raw(
                        s.settings_raw_backdrop.as_ref(),
                        defaults.blur_intensity,
                        w,
                        h,
                    )
                });
                sett.set_backdrop_image(capture.image);
                sett.set_backdrop_luminance(capture.luminance);
            }
        });
    }

    // =========================================================================
    // System Tray (DownloadTray) Callbacks
    // =========================================================================
    {
        let weak = ui.as_weak();
        tray.on_open_bar(move || {
            if let Some(ui) = weak.upgrade() {
                show_overlay_with_backdrop(&ui);
            }
        });
    }

    {
        let hist_w = history_ui.as_weak();
        tray.on_open_history(move || {
            if let Some(hist) = hist_w.upgrade() {
                show_history_window(&hist, None);
            }
        });
    }

    {
        tray.on_open_downloads_folder(move || {
            let dir = with_state(|s| s.config_snapshot().download_dir_path());
            open_folder_in_explorer(&dir);
        });
    }

    {
        let s_weak = settings_ui.as_weak();
        let rt_handle = handle.clone();
        tray.on_open_settings(move || {
            if let Some(s_ui) = s_weak.upgrade() {
                show_settings_window(&s_ui, &rt_handle);
            }
        });
    }

    {
        let bar_weak = ui.as_weak();
        let hud_weak = hud_ui.as_weak();
        let hist_weak = history_ui.as_weak();
        let s_weak = settings_ui.as_weak();
        tray.on_quit_requested(move || {
            stop_focus_watcher();
            HUD_PRUNE_TIMER.with(|t| t.stop());
            with_state(|s| {
                s.cancel_all_downloads();
                save_history(&s.history);
            });
            if let Some(w) = bar_weak.upgrade() {
                let _ = w.hide();
            }
            if let Some(w) = hud_weak.upgrade() {
                let _ = w.hide();
            }
            if let Some(w) = hist_weak.upgrade() {
                let _ = w.hide();
            }
            if let Some(w) = s_weak.upgrade() {
                let _ = w.hide();
            }
            let _ = slint::quit_event_loop();
        });
    }

    // =========================================================================
    // Global Shortcut (Double-Alt)
    // =========================================================================
    let active_shortcut = Arc::new(AtomicU32::new(hotkey::DOUBLE_ALT));
    let shortcut_stop = Arc::new(AtomicBool::new(false));
    let shortcut_weak = ui.as_weak();
    let shortcut_monitor = hotkey::spawn_shortcut_monitor(
        Arc::clone(&active_shortcut),
        Arc::clone(&hotkey_enabled_flag),
        Arc::clone(&double_tap_window_ms),
        Arc::clone(&shortcut_stop),
        move || {
            let weak = shortcut_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    toggle_overlay(&ui);
                }
            });
        },
    )?;

    if !start_minimized {
        show_overlay_with_backdrop(&ui);
    }

    let run_result = slint::run_event_loop_until_quit();

    stop_focus_watcher();
    HUD_PRUNE_TIMER.with(|t| t.stop());
    shortcut_stop.store(true, Ordering::Release);
    let _ = shortcut_monitor.join();
    with_state(|s| {
        s.cancel_all_downloads();
        save_history(&s.history);
    });

    run_result?;
    Ok(())
}
