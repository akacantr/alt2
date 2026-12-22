use crate::backdrop::{BlurIntensity, RawBackdropCapture};
use crate::errors::ParsedError;
use crate::history::HistoryRecord;
use crate::queue::DownloadManager;
use alt2_core::QualityOption;
use serde::{Deserialize, Deserializer, Serialize};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Instant;
use windows_sys::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    Analyzing,
    Selecting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MaxConcurrent {
    One,
    Two,
    #[default]
    Three,
    Four,
    Unlimited,
}

impl MaxConcurrent {
    pub fn to_index(self) -> i32 {
        match self {
            Self::One => 0,
            Self::Two => 1,
            Self::Three => 2,
            Self::Four => 3,
            Self::Unlimited => 4,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            0 => Self::One,
            1 => Self::Two,
            3 => Self::Four,
            4 => Self::Unlimited,
            _ => Self::Three,
        }
    }

    pub fn limit(self) -> Option<usize> {
        match self {
            Self::One => Some(1),
            Self::Two => Some(2),
            Self::Three => Some(3),
            Self::Four => Some(4),
            Self::Unlimited => None,
        }
    }
}

impl<'de> Deserialize<'de> for MaxConcurrent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "one" | "1" => Self::One,
            "two" | "2" => Self::Two,
            "four" | "4" => Self::Four,
            "unlimited" => Self::Unlimited,
            _ => Self::Three,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
    System,
}

impl ThemeMode {
    pub fn to_index(self) -> i32 {
        match self {
            Self::Dark => 0,
            Self::Light => 1,
            Self::System => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Light,
            2 => Self::System,
            _ => Self::Dark,
        }
    }

    pub fn is_light(self) -> bool {
        match self {
            Self::Dark => false,
            Self::Light => true,
            Self::System => crate::winutil::windows_uses_light_theme(),
        }
    }
}

impl<'de> Deserialize<'de> for ThemeMode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "system" | "auto" => Self::System,
            _ => Self::Dark,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GlassTint {
    LightFrosted,
    #[default]
    DarkFrosted,
    Clear,
}

impl GlassTint {
    pub fn to_index(self) -> i32 {
        match self {
            Self::LightFrosted => 0,
            Self::DarkFrosted => 1,
            Self::Clear => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            0 => Self::LightFrosted,
            2 => Self::Clear,
            _ => Self::DarkFrosted,
        }
    }
}

impl<'de> Deserialize<'de> for GlassTint {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "light_frosted" | "light" => Self::LightFrosted,
            "clear" => Self::Clear,
            _ => Self::DarkFrosted,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnimationSpeed {
    Off,
    Fast,
    #[default]
    Normal,
    Smooth,
}

impl AnimationSpeed {
    pub fn to_index(self) -> i32 {
        match self {
            Self::Off => 0,
            Self::Fast => 1,
            Self::Normal => 2,
            Self::Smooth => 3,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            0 => Self::Off,
            1 => Self::Fast,
            3 => Self::Smooth,
            _ => Self::Normal,
        }
    }

    pub fn duration_ms(self) -> u64 {
        match self {
            Self::Off => 0,
            Self::Fast => 120,
            Self::Normal => 220,
            Self::Smooth => 340,
        }
    }
}

impl<'de> Deserialize<'de> for AnimationSpeed {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "0" | "0ms" => Self::Off,
            "fast" | "120" | "120ms" => Self::Fast,
            "smooth" | "340" | "340ms" => Self::Smooth,
            _ => Self::Normal,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BarPosition {
    #[default]
    BottomCenter,
    Center,
    TopCenter,
}

impl BarPosition {
    pub fn to_index(self) -> i32 {
        match self {
            Self::BottomCenter => 0,
            Self::Center => 1,
            Self::TopCenter => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Center,
            2 => Self::TopCenter,
            _ => Self::BottomCenter,
        }
    }
}

impl<'de> Deserialize<'de> for BarPosition {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "center" => Self::Center,
            "top_center" | "top" => Self::TopCenter,
            _ => Self::BottomCenter,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultQuality {
    Best,
    P2160,
    P1440,
    #[default]
    P1080,
    P720,
    P480,
    AudioOnly,
}

impl DefaultQuality {
    pub fn to_index(self) -> i32 {
        match self {
            Self::Best => 0,
            Self::P2160 => 1,
            Self::P1440 => 2,
            Self::P1080 => 3,
            Self::P720 => 4,
            Self::P480 => 5,
            Self::AudioOnly => 6,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            0 => Self::Best,
            1 => Self::P2160,
            2 => Self::P1440,
            4 => Self::P720,
            5 => Self::P480,
            6 => Self::AudioOnly,
            _ => Self::P1080,
        }
    }

    pub fn target_height(self) -> Option<u32> {
        match self {
            Self::P2160 => Some(2160),
            Self::P1440 => Some(1440),
            Self::P1080 => Some(1080),
            Self::P720 => Some(720),
            Self::P480 => Some(480),
            Self::Best | Self::AudioOnly => None,
        }
    }

    fn parse_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "best" | "en iyi kalite" => Self::Best,
            "2160p" | "p2160" | "4k" => Self::P2160,
            "1440p" | "p1440" | "2k" => Self::P1440,
            "720p" | "p720" => Self::P720,
            "480p" | "p480" => Self::P480,
            "audio_only" | "audio_wav" | "only sound" | "only sound (wav)" | "sadece ses"
            | "wav" => Self::AudioOnly,
            _ => Self::P1080,
        }
    }
}

impl<'de> Deserialize<'de> for DefaultQuality {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(Self::parse_str(&raw))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioFormat {
    #[default]
    Wav,
    Mp3,
    M4a,
    Flac,
    Opus,
}

impl AudioFormat {
    pub fn to_index(self) -> i32 {
        match self {
            Self::Wav => 0,
            Self::Mp3 => 1,
            Self::M4a => 2,
            Self::Flac => 3,
            Self::Opus => 4,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Mp3,
            2 => Self::M4a,
            3 => Self::Flac,
            4 => Self::Opus,
            _ => Self::Wav,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Flac => "flac",
            Self::Opus => "opus",
        }
    }
}

impl<'de> Deserialize<'de> for AudioFormat {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "mp3" => Self::Mp3,
            "m4a" => Self::M4a,
            "flac" => Self::Flac,
            "opus" => Self::Opus,
            _ => Self::Wav,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoContainer {
    Auto,
    #[default]
    Mp4,
    Mkv,
    Webm,
}

impl VideoContainer {
    pub fn to_index(self) -> i32 {
        match self {
            Self::Auto => 0,
            Self::Mp4 => 1,
            Self::Mkv => 2,
            Self::Webm => 3,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            0 => Self::Auto,
            2 => Self::Mkv,
            3 => Self::Webm,
            _ => Self::Mp4,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Webm => "webm",
        }
    }
}

impl<'de> Deserialize<'de> for VideoContainer {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Self::Auto,
            "mkv" => Self::Mkv,
            "webm" => Self::Webm,
            _ => Self::Mp4,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FilenameTemplate {
    #[default]
    Title,
    UploaderTitle,
    DateTitle,
    Custom,
}

impl FilenameTemplate {
    pub fn to_index(self) -> i32 {
        match self {
            Self::Title => 0,
            Self::UploaderTitle => 1,
            Self::DateTitle => 2,
            Self::Custom => 3,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::UploaderTitle,
            2 => Self::DateTitle,
            3 => Self::Custom,
            _ => Self::Title,
        }
    }

    pub fn resolve(self, custom: &str) -> String {
        match self {
            Self::Title => "%(title)s.%(ext)s".to_string(),
            Self::UploaderTitle => "%(uploader)s - %(title)s.%(ext)s".to_string(),
            Self::DateTitle => "%(upload_date)s - %(title)s.%(ext)s".to_string(),
            Self::Custom => {
                let trimmed = custom.trim();
                if trimmed.is_empty() {
                    "%(title)s.%(ext)s".to_string()
                } else {
                    trimmed.to_string()
                }
            }
        }
    }
}

impl<'de> Deserialize<'de> for FilenameTemplate {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "uploader_title" | "uploader - title" => Self::UploaderTitle,
            "date_title" | "date - title" => Self::DateTitle,
            "custom" => Self::Custom,
            _ => Self::Title,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BrowserCookies {
    #[default]
    None,
    Chrome,
    Edge,
    Firefox,
    Brave,
    Opera,
}

impl BrowserCookies {
    pub fn to_index(self) -> i32 {
        match self {
            Self::None => 0,
            Self::Chrome => 1,
            Self::Edge => 2,
            Self::Firefox => 3,
            Self::Brave => 4,
            Self::Opera => 5,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Chrome,
            2 => Self::Edge,
            3 => Self::Firefox,
            4 => Self::Brave,
            5 => Self::Opera,
            _ => Self::None,
        }
    }

    pub fn ytdlp_browser(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Chrome => Some("chrome"),
            Self::Edge => Some("edge"),
            Self::Firefox => Some("firefox"),
            Self::Brave => Some("brave"),
            Self::Opera => Some("opera"),
        }
    }
}

impl<'de> Deserialize<'de> for BrowserCookies {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "chrome" => Self::Chrome,
            "edge" => Self::Edge,
            "firefox" => Self::Firefox,
            "brave" => Self::Brave,
            "opera" => Self::Opera,
            _ => Self::None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeedLimit {
    #[default]
    Unlimited,
    Mb2,
    Mb5,
    Mb10,
    Mb25,
}

impl SpeedLimit {
    pub fn to_index(self) -> i32 {
        match self {
            Self::Unlimited => 0,
            Self::Mb2 => 1,
            Self::Mb5 => 2,
            Self::Mb10 => 3,
            Self::Mb25 => 4,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Mb2,
            2 => Self::Mb5,
            3 => Self::Mb10,
            4 => Self::Mb25,
            _ => Self::Unlimited,
        }
    }

    pub fn ytdlp_rate(self) -> Option<&'static str> {
        match self {
            Self::Unlimited => None,
            Self::Mb2 => Some("2M"),
            Self::Mb5 => Some("5M"),
            Self::Mb10 => Some("10M"),
            Self::Mb25 => Some("25M"),
        }
    }

    pub fn kib_per_sec(self) -> Option<u32> {
        match self {
            Self::Unlimited => None,
            Self::Mb2 => Some(2 * 1024),
            Self::Mb5 => Some(5 * 1024),
            Self::Mb10 => Some(10 * 1024),
            Self::Mb25 => Some(25 * 1024),
        }
    }
}

impl<'de> Deserialize<'de> for SpeedLimit {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(match raw.trim().to_ascii_lowercase().as_str() {
            "mb2" | "2m" | "2 mb/s" => Self::Mb2,
            "mb5" | "5m" | "5 mb/s" => Self::Mb5,
            "mb10" | "10m" | "10 mb/s" => Self::Mb10,
            "mb25" | "25m" | "25 mb/s" => Self::Mb25,
            _ => Self::Unlimited,
        })
    }
}

#[derive(Debug, Clone)]
pub struct FormatChoice {
    pub label: String,
    pub is_default: bool,
    pub is_audio_only: bool,
    pub option: QualityOption,
}

#[derive(Debug, Clone)]
pub struct MediaSelection {
    pub url: String,
    pub title: String,
    pub uploader: String,
    pub media_line: String,
    pub duration_secs: Option<f64>,
    pub is_direct_file: bool,
    pub is_gif: bool,
    pub source_fps: Option<f64>,
    pub formats: Vec<FormatChoice>,
    pub thumbnail: Option<SharedPixelBuffer<Rgba8Pixel>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    // General
    pub start_minimized: bool,
    pub hotkey_enabled: bool,
    pub double_alt_sensitivity_ms: u32,
    pub auto_hide_on_focus_loss: bool,
    pub auto_paste_clipboard: bool,
    #[serde(alias = "sound_success")]
    pub play_sound_on_complete: bool,
    #[serde(alias = "sound_failure")]
    pub play_error_sound: bool,
    pub sound_volume: u8,

    // Appearance
    #[serde(alias = "theme")]
    pub theme_mode: ThemeMode,
    pub blur_intensity: BlurIntensity,
    pub glass_tint: GlassTint,
    pub animation_speed: AnimationSpeed,
    pub bar_position: BarPosition,
    pub edge_margin_px: u32,
    pub hide_progress_delay_ms: u32,

    // Downloads
    pub download_directory: String,
    pub default_quality: DefaultQuality,
    pub audio_format: AudioFormat,
    #[serde(alias = "preferred_format")]
    pub video_container: VideoContainer,
    pub filename_template: FilenameTemplate,
    pub custom_filename_template: String,
    pub quick_download: bool,
    pub auto_convert_gif: bool,
    pub embed_metadata: bool,
    pub embed_subtitles: bool,
    pub browser_cookies: BrowserCookies,
    pub max_concurrent: MaxConcurrent,

    // System
    pub speed_limit: SpeedLimit,
    pub advanced_args: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            start_minimized: true,
            hotkey_enabled: true,
            double_alt_sensitivity_ms: 450,
            auto_hide_on_focus_loss: true,
            auto_paste_clipboard: false,
            play_sound_on_complete: true,
            play_error_sound: true,
            sound_volume: 75,
            theme_mode: ThemeMode::Dark,
            blur_intensity: BlurIntensity::Medium,
            glass_tint: GlassTint::DarkFrosted,
            animation_speed: AnimationSpeed::Normal,
            bar_position: BarPosition::BottomCenter,
            edge_margin_px: 28,
            hide_progress_delay_ms: 400,
            download_directory: default_downloads_dir().to_string_lossy().into_owned(),
            default_quality: DefaultQuality::P1080,
            audio_format: AudioFormat::Wav,
            video_container: VideoContainer::Mp4,
            filename_template: FilenameTemplate::Title,
            custom_filename_template: "%(uploader)s/%(title)s.%(ext)s".to_string(),
            quick_download: false,
            auto_convert_gif: true,
            embed_metadata: false,
            embed_subtitles: false,
            browser_cookies: BrowserCookies::None,
            max_concurrent: MaxConcurrent::Three,
            speed_limit: SpeedLimit::Unlimited,
            advanced_args: String::new(),
        }
    }
}

impl AppConfig {
    pub fn download_dir_path(&self) -> PathBuf {
        let trimmed = self.download_directory.trim();
        if trimmed.is_empty() {
            default_downloads_dir()
        } else {
            PathBuf::from(trimmed)
        }
    }

    pub fn sensitivity_index(&self) -> i32 {
        match self.double_alt_sensitivity_ms {
            0..=300 => 0,   // 250ms
            301..=400 => 1, // 350ms
            401..=525 => 2, // 450ms
            _ => 3,         // 600ms
        }
    }

    pub fn sensitivity_from_index(idx: i32) -> u32 {
        match idx {
            0 => 250,
            1 => 350,
            3 => 600,
            _ => 450,
        }
    }

    pub fn volume_index(&self) -> i32 {
        match self.sound_volume {
            0..=37 => 0,  // 25%
            38..=62 => 1, // 50%
            63..=87 => 2, // 75%
            _ => 3,       // 100%
        }
    }

    pub fn volume_from_index(idx: i32) -> u8 {
        match idx {
            0 => 25,
            1 => 50,
            3 => 100,
            _ => 75,
        }
    }

    pub fn edge_margin_index(&self) -> i32 {
        match self.edge_margin_px {
            0..=22 => 0,  // 16px
            23..=38 => 1, // 28px
            39..=56 => 2, // 48px
            _ => 3,       // 64px
        }
    }

    pub fn edge_margin_from_index(idx: i32) -> u32 {
        match idx {
            0 => 16,
            2 => 48,
            3 => 64,
            _ => 28,
        }
    }

    pub fn progress_delay_index(&self) -> i32 {
        match self.hide_progress_delay_ms {
            0..=600 => 0,    // 0.4s
            601..=1150 => 1, // 0.8s
            _ => 2,          // 1.5s
        }
    }

    pub fn progress_delay_from_index(idx: i32) -> u32 {
        match idx {
            1 => 800,
            2 => 1500,
            _ => 400,
        }
    }
}

pub type SharedConfig = Arc<RwLock<AppConfig>>;

pub fn default_downloads_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        return PathBuf::from(profile).join("Downloads");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join("Downloads");
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn config_dir_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|p| p.join("alt2"))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn config_file_path() -> PathBuf {
    config_dir_path().join("settings.json")
}

pub fn load_config() -> AppConfig {
    let path = config_file_path();
    let Ok(raw) = fs::read_to_string(&path) else {
        return AppConfig::default();
    };
    serde_json::from_str::<AppConfig>(&raw).unwrap_or_default()
}

/// Atomically persists `AppConfig` to `%APPDATA%\alt2\settings.json` via a
/// temporary file + `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`.
pub fn save_config(config: &AppConfig) {
    let path = config_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let Ok(json) = serde_json::to_string_pretty(config) else {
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
        let _ = fs::rename(&tmp_path, &path);
    }
}

pub struct AppState {
    pub phase: Phase,
    pub probe_generation: u64,
    pub last_submitted_url: String,
    pub last_error: Option<ParsedError>,
    pub selection: Option<MediaSelection>,
    pub config: SharedConfig,
    pub queue: DownloadManager,
    pub history: Vec<HistoryRecord>,
    pub is_visible: bool,
    pub bar_visibility_gen: u64,
    pub bar_opened_at: Option<Instant>,
    pub hud_visible: bool,
    pub hud_height_px: f32,
    pub settings_visible: bool,
    pub settings_visibility_gen: u64,
    pub settings_raw_backdrop: Option<RawBackdropCapture>,
    pub history_visible: bool,
    pub history_visibility_gen: u64,
    pub history_raw_backdrop: Option<RawBackdropCapture>,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new(Arc::new(RwLock::new(AppConfig::default())), Vec::new())
    }
}

impl AppState {
    pub fn new(config: SharedConfig, history: Vec<HistoryRecord>) -> Self {
        let next_id = history.iter().map(|r| r.id).max().unwrap_or(0) + 1;
        Self {
            phase: Phase::Idle,
            probe_generation: 0,
            last_submitted_url: String::new(),
            last_error: None,
            selection: None,
            config,
            queue: DownloadManager::new(next_id),
            history,
            is_visible: false,
            bar_visibility_gen: 0,
            bar_opened_at: None,
            hud_visible: false,
            hud_height_px: 0.0,
            settings_visible: false,
            settings_visibility_gen: 0,
            settings_raw_backdrop: None,
            history_visible: false,
            history_visibility_gen: 0,
            history_raw_backdrop: None,
        }
    }

    pub fn config_snapshot(&self) -> AppConfig {
        self.config.read().unwrap().clone()
    }

    pub fn update_config(&self, mutate: impl FnOnce(&mut AppConfig)) -> AppConfig {
        let updated = {
            let mut guard = self.config.write().unwrap();
            mutate(&mut guard);
            guard.clone()
        };
        save_config(&updated);
        updated
    }

    pub fn cancel_all_downloads(&mut self) {
        self.queue.cancel_all();
    }

    pub fn reset_to_idle(&mut self) {
        self.probe_generation = self.probe_generation.wrapping_add(1);
        self.phase = Phase::Idle;
        self.selection = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_config_defaults_are_sane() {
        let cfg = AppConfig::default();
        assert!(cfg.start_minimized);
        assert!(cfg.hotkey_enabled);
        assert_eq!(cfg.double_alt_sensitivity_ms, 450);
        assert!(cfg.auto_hide_on_focus_loss);
        assert!(!cfg.auto_paste_clipboard);
        assert!(cfg.play_sound_on_complete);
        assert!(cfg.play_error_sound);
        assert_eq!(cfg.sound_volume, 75);
        assert_eq!(cfg.theme_mode, ThemeMode::Dark);
        assert_eq!(cfg.blur_intensity, BlurIntensity::Medium);
        assert_eq!(cfg.glass_tint, GlassTint::DarkFrosted);
        assert_eq!(cfg.animation_speed, AnimationSpeed::Normal);
        assert_eq!(cfg.bar_position, BarPosition::BottomCenter);
        assert_eq!(cfg.edge_margin_px, 28);
        assert_eq!(cfg.hide_progress_delay_ms, 400);
        assert_eq!(cfg.default_quality, DefaultQuality::P1080);
        assert_eq!(cfg.audio_format, AudioFormat::Wav);
        assert_eq!(cfg.video_container, VideoContainer::Mp4);
        assert_eq!(cfg.filename_template, FilenameTemplate::Title);
        assert!(!cfg.quick_download);
        assert!(cfg.auto_convert_gif);
        assert!(!cfg.embed_metadata);
        assert!(!cfg.embed_subtitles);
        assert_eq!(cfg.browser_cookies, BrowserCookies::None);
        assert_eq!(cfg.speed_limit, SpeedLimit::Unlimited);
    }

    #[test]
    fn legacy_settings_json_deserializes_cleanly_with_aliases_and_defaults() {
        let legacy_json = r#"{
            "download_directory": "C:\\Users\\test\\Videos",
            "sound_success": false,
            "default_quality": "En iyi kalite",
            "preferred_format": "MKV",
            "theme": "dark",
            "launch_at_startup": true
        }"#;
        let cfg: AppConfig = serde_json::from_str(legacy_json).expect("legacy json parses");
        assert_eq!(cfg.download_directory, r"C:\Users\test\Videos");
        assert!(!cfg.play_sound_on_complete);
        assert_eq!(cfg.default_quality, DefaultQuality::Best);
        assert_eq!(cfg.video_container, VideoContainer::Mkv);
        assert!(cfg.start_minimized);
        assert!(cfg.auto_convert_gif);
        assert!(cfg.auto_hide_on_focus_loss);
        assert_eq!(cfg.animation_speed, AnimationSpeed::Normal);
    }

    #[test]
    fn animation_speed_durations_match_spec() {
        assert_eq!(AnimationSpeed::Off.duration_ms(), 0);
        assert_eq!(AnimationSpeed::Fast.duration_ms(), 120);
        assert_eq!(AnimationSpeed::Normal.duration_ms(), 220);
        assert_eq!(AnimationSpeed::Smooth.duration_ms(), 340);
    }

    #[test]
    fn filename_templates_resolve_correctly() {
        assert_eq!(FilenameTemplate::Title.resolve(""), "%(title)s.%(ext)s");
        assert_eq!(
            FilenameTemplate::UploaderTitle.resolve(""),
            "%(uploader)s - %(title)s.%(ext)s"
        );
        assert_eq!(
            FilenameTemplate::DateTitle.resolve(""),
            "%(upload_date)s - %(title)s.%(ext)s"
        );
        assert_eq!(
            FilenameTemplate::Custom.resolve("%(uploader)s/%(title)s.%(ext)s"),
            "%(uploader)s/%(title)s.%(ext)s"
        );
        assert_eq!(FilenameTemplate::Custom.resolve("   "), "%(title)s.%(ext)s");
    }

    #[test]
    fn roundtrip_serialization_preserves_all_settings() {
        let cfg = AppConfig {
            start_minimized: false,
            hotkey_enabled: false,
            double_alt_sensitivity_ms: 350,
            auto_hide_on_focus_loss: false,
            auto_paste_clipboard: true,
            play_sound_on_complete: false,
            play_error_sound: false,
            sound_volume: 50,
            theme_mode: ThemeMode::Light,
            blur_intensity: BlurIntensity::High,
            glass_tint: GlassTint::LightFrosted,
            animation_speed: AnimationSpeed::Smooth,
            bar_position: BarPosition::TopCenter,
            edge_margin_px: 48,
            hide_progress_delay_ms: 1500,
            download_directory: r"D:\Media".into(),
            default_quality: DefaultQuality::AudioOnly,
            audio_format: AudioFormat::Flac,
            video_container: VideoContainer::Auto,
            filename_template: FilenameTemplate::Custom,
            custom_filename_template: "%(id)s.%(ext)s".into(),
            quick_download: true,
            auto_convert_gif: false,
            embed_metadata: true,
            embed_subtitles: true,
            browser_cookies: BrowserCookies::Firefox,
            max_concurrent: MaxConcurrent::Four,
            speed_limit: SpeedLimit::Mb10,
            advanced_args: "--no-mtime".into(),
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.max_concurrent, MaxConcurrent::Four);
        assert!(!parsed.start_minimized);
        assert_eq!(parsed.double_alt_sensitivity_ms, 350);
        assert!(parsed.auto_paste_clipboard);
        assert_eq!(parsed.sound_volume, 50);
        assert_eq!(parsed.glass_tint, GlassTint::LightFrosted);
        assert_eq!(parsed.animation_speed, AnimationSpeed::Smooth);
        assert_eq!(parsed.bar_position, BarPosition::TopCenter);
        assert_eq!(parsed.audio_format, AudioFormat::Flac);
        assert_eq!(parsed.video_container, VideoContainer::Auto);
        assert_eq!(parsed.browser_cookies, BrowserCookies::Firefox);
        assert_eq!(parsed.speed_limit, SpeedLimit::Mb10);
        assert_eq!(parsed.advanced_args, "--no-mtime");
    }
}
