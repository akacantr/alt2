use super::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct AppSettings {
    pub(super) download_directory: String,
    pub(super) preferred_format: String,
    pub(super) default_quality: String,
    pub(super) audio_format: String,
    pub(super) audio_quality: String,
    pub(super) subtitle_mode: String,
    pub(super) embed_metadata: bool,
    pub(super) embed_thumbnail: bool,
    pub(super) advanced_args: String,
    pub(super) shortcut_key: String,
    pub(super) shortcut_modifiers: u8,
    pub(super) language: String,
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

pub(super) struct SettingsForm<'a> {
    pub(super) directory: &'a str,
    pub(super) format: i32,
    pub(super) quality: i32,
    pub(super) audio_format: i32,
    pub(super) audio_quality: i32,
    pub(super) subtitles: i32,
    pub(super) metadata: i32,
    pub(super) thumbnail: i32,
    pub(super) advanced_args: &'a str,
    pub(super) shortcut_key: &'a str,
    pub(super) shortcut_modifiers: i32,
    pub(super) language_preference: i32,
}

pub(super) fn language_preference_value(index: i32) -> &'static str {
    match index {
        1 => "tr",
        2 => "en",
        _ => "auto",
    }
}

pub(super) fn language_preference_index(preference: &str) -> i32 {
    match preference {
        "tr" => 1,
        "en" => 2,
        _ => 0,
    }
}

pub(super) fn resolve_language(preference: &str) -> i32 {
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

pub(super) fn localized(ui: &BarWindow, turkish: &str, english: &str) -> SharedString {
    if ui.get_ui_language() == 1 {
        english.into()
    } else {
        turkish.into()
    }
}

pub(super) fn localize_quality_label(label: &str, language: i32) -> String {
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

pub(super) fn load_settings() -> AppSettings {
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

pub(super) fn settings_file_path() -> Result<PathBuf, String> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|path| path.join("alt2").join("settings.json"))
        .ok_or_else(|| "APPDATA ortam değişkeni tanımlı değil".to_string())
}

pub(super) fn save_settings(ui: &BarWindow, form: SettingsForm<'_>) -> bool {
    let SettingsForm {
        directory,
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
    } = form;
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

pub(super) fn absolute_download_directory(directory: &str) -> Result<PathBuf, std::io::Error> {
    let path = PathBuf::from(directory);
    if path.is_absolute() {
        Ok(path)
    } else {
        std::env::current_dir().map(|current| current.join(path))
    }
}

pub(super) fn format_index(format: &str) -> i32 {
    PREFERRED_FORMATS
        .iter()
        .position(|candidate| *candidate == format)
        .unwrap_or(0) as i32
}

pub(super) fn quality_index(quality: &str) -> i32 {
    DEFAULT_QUALITIES
        .iter()
        .position(|candidate| *candidate == quality)
        .unwrap_or(0) as i32
}

pub(super) fn migrate_default_quality(quality: &str) -> &str {
    if quality == "En yüksek mevcut" {
        "En iyi kalite"
    } else {
        quality
    }
}

pub(super) fn audio_format_index(format: &str) -> i32 {
    AUDIO_FORMATS
        .iter()
        .position(|candidate| *candidate == format)
        .unwrap_or(0) as i32
}

pub(super) fn audio_quality_index(quality: &str) -> i32 {
    AUDIO_QUALITIES
        .iter()
        .position(|candidate| *candidate == quality)
        .unwrap_or(0) as i32
}

pub(super) fn subtitle_index(mode: &str) -> i32 {
    SUBTITLE_OPTIONS
        .iter()
        .position(|candidate| *candidate == mode)
        .unwrap_or(0) as i32
}
