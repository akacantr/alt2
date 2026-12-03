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
    pub(super) download_concurrency: usize,
    pub(super) speed_limit_kib: u32,
    pub(super) sound_success: bool,
    pub(super) sound_failure: bool,
    pub(super) theme: String,
    pub(super) accent: String,
    pub(super) layout_mode: String,
    pub(super) shortcut_profiles: Vec<ShortcutProfile>,
    pub(super) active_shortcut_profile: usize,
    pub(super) launch_at_startup: bool,
    pub(super) check_updates_on_startup: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ShortcutProfile {
    pub(super) name: String,
    pub(super) key: String,
    pub(super) modifiers: u8,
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
            download_concurrency: 2,
            speed_limit_kib: 0,
            sound_success: false,
            sound_failure: false,
            theme: "dark".to_string(),
            accent: "blue".to_string(),
            layout_mode: "auto".to_string(),
            shortcut_profiles: vec![
                ShortcutProfile {
                    name: "Default".into(),
                    key: "DoubleAlt".into(),
                    modifiers: 0,
                },
                ShortcutProfile {
                    name: "Profile 2".into(),
                    key: "Disabled".into(),
                    modifiers: 0,
                },
                ShortcutProfile {
                    name: "Profile 3".into(),
                    key: "Disabled".into(),
                    modifiers: 0,
                },
            ],
            active_shortcut_profile: 0,
            launch_at_startup: false,
            check_updates_on_startup: false,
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
    pub(super) download_concurrency: i32,
    pub(super) speed_limit: i32,
    pub(super) sound_success: i32,
    pub(super) sound_failure: i32,
    pub(super) theme: i32,
    pub(super) launch_at_startup: bool,
    pub(super) check_updates_on_startup: bool,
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

fn download_concurrency_value(index: i32) -> usize {
    index.clamp(1, 32) as usize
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
            crate::diagnostic_log!("Ayar dosyası konumu belirlenemedi: {error}");
            return AppSettings::default();
        }
    };

    let settings = read_settings_with_backup(&path).unwrap_or_default();
    normalize_settings(settings)
}

fn normalize_settings(mut settings: AppSettings) -> AppSettings {
    if settings.download_directory.trim().is_empty() {
        settings.download_directory = AppSettings::default().download_directory;
    } else if let Ok(directory) = absolute_download_directory(&settings.download_directory) {
        settings.download_directory = directory.to_string_lossy().into_owned();
    } else {
        crate::diagnostic_log!(
            "Ayar dosyasındaki indirme konumu çözümlenemedi; varsayılan kullanılacak."
        );
        settings.download_directory = AppSettings::default().download_directory;
    }
    if !PREFERRED_FORMATS.contains(&settings.preferred_format.as_str()) {
        crate::diagnostic_log!("Ayar dosyasındaki video biçimi geçersiz; MP4 kullanılacak.");
        settings.preferred_format = PREFERRED_FORMATS[0].to_string();
    }
    if settings.default_quality == "En yüksek mevcut" {
        settings.default_quality = migrate_default_quality(&settings.default_quality).into();
    }
    if !DEFAULT_QUALITIES.contains(&settings.default_quality.as_str()) {
        crate::diagnostic_log!(
            "Ayar dosyasındaki kalite tercihi geçersiz; en iyi kalite kullanılacak."
        );
        settings.default_quality = DEFAULT_QUALITIES[0].to_string();
    }
    if !AUDIO_FORMATS.contains(&settings.audio_format.as_str()) {
        crate::diagnostic_log!("Ayar dosyasındaki ses biçimi geçersiz; MP3 kullanılacak.");
        settings.audio_format = AUDIO_FORMATS[0].to_string();
    }
    if !AUDIO_QUALITIES.contains(&settings.audio_quality.as_str()) {
        crate::diagnostic_log!(
            "Ayar dosyasındaki ses kalitesi geçersiz; en iyi kalite kullanılacak."
        );
        settings.audio_quality = AUDIO_QUALITIES[0].to_string();
    }
    if !SUBTITLE_OPTIONS.contains(&settings.subtitle_mode.as_str()) {
        crate::diagnostic_log!("Ayar dosyasındaki altyazı tercihi geçersiz; kapalı kullanılacak.");
        settings.subtitle_mode = SUBTITLE_OPTIONS[0].to_string();
    }
    if let Err(error) = parse_advanced_args(&settings.advanced_args) {
        crate::diagnostic_log!("Ayar dosyasındaki gelişmiş yt-dlp seçenekleri geçersiz: {error}");
        settings.advanced_args.clear();
    }
    if shortcut_code(&settings.shortcut_key, settings.shortcut_modifiers).is_err() {
        crate::diagnostic_log!("Ayar dosyasındaki kısayol geçersiz; çift Alt kullanılacak.");
        settings.shortcut_key = "DoubleAlt".into();
        settings.shortcut_modifiers = 0;
    }
    if !matches!(settings.language.as_str(), "auto" | "tr" | "en") {
        crate::diagnostic_log!("Ayar dosyasındaki dil tercihi geçersiz; sistem dili kullanılacak.");
        settings.language = "auto".into();
    }
    settings.download_concurrency = settings.download_concurrency.clamp(1, 32);
    settings.speed_limit_kib = settings.speed_limit_kib.min(1_048_576);
    if !matches!(settings.theme.as_str(), "dark" | "light") {
        settings.theme = "dark".into();
    }
    // Accent color and window layout are no longer user-facing preferences.
    settings.accent = "blue".into();
    settings.layout_mode = "auto".into();
    if settings.shortcut_profiles.is_empty() {
        settings.shortcut_profiles.push(ShortcutProfile {
            name: "Default".into(),
            key: settings.shortcut_key.clone(),
            modifiers: settings.shortcut_modifiers,
        });
    }
    if settings.active_shortcut_profile == 0
        && settings.shortcut_profiles[0].name == "Default"
        && settings.shortcut_profiles[0].key == "DoubleAlt"
        && (settings.shortcut_key != "DoubleAlt" || settings.shortcut_modifiers != 0)
    {
        settings.shortcut_profiles[0].key = settings.shortcut_key.clone();
        settings.shortcut_profiles[0].modifiers = settings.shortcut_modifiers;
    }
    settings.shortcut_profiles.truncate(3);
    while settings.shortcut_profiles.len() < 3 {
        let index = settings.shortcut_profiles.len() + 1;
        settings.shortcut_profiles.push(ShortcutProfile {
            name: format!("Profile {index}"),
            key: "Disabled".into(),
            modifiers: 0,
        });
    }
    for profile in &mut settings.shortcut_profiles {
        if shortcut_code(&profile.key, profile.modifiers).is_err() {
            profile.key = "DoubleAlt".into();
            profile.modifiers = 0;
        }
    }
    deduplicate_shortcut_profiles(&mut settings.shortcut_profiles);
    // Resolve the shortcut from the profile that was active in the legacy
    // settings file before collapsing the old multi-profile model.
    settings.active_shortcut_profile = settings.active_shortcut_profile.min(2);
    settings.shortcut_key = settings.shortcut_profiles[settings.active_shortcut_profile]
        .key
        .clone();
    settings.shortcut_modifiers =
        settings.shortcut_profiles[settings.active_shortcut_profile].modifiers;
    settings.active_shortcut_profile = 0;
    settings.shortcut_profiles[0].name = "Default".into();
    settings.shortcut_profiles[0].key = settings.shortcut_key.clone();
    settings.shortcut_profiles[0].modifiers = settings.shortcut_modifiers;
    for profile in settings.shortcut_profiles.iter_mut().skip(1) {
        profile.key = "Disabled".into();
        profile.modifiers = 0;
    }
    settings
}

fn read_settings_with_backup(path: &Path) -> Option<AppSettings> {
    match fs::read_to_string(path) {
        Ok(contents) => match serde_json::from_str::<AppSettings>(&contents) {
            Ok(settings) => return Some(settings),
            Err(error) => {
                crate::diagnostic_log!("Ayar dosyası çözümlenemedi; karantinaya alınıyor: {error}");
                quarantine_settings_file(path);
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => crate::diagnostic_log!("Ayar dosyası okunamadı: {error}"),
    }

    let backup = path.with_extension("json.bak");
    match fs::read_to_string(&backup) {
        Ok(contents) => match serde_json::from_str::<AppSettings>(&contents) {
            Ok(settings) => {
                crate::diagnostic_log!("Geçerli ayar yedeği geri yüklendi.");
                Some(settings)
            }
            Err(error) => {
                crate::diagnostic_log!("Ayar yedeği çözümlenemedi; karantinaya alınıyor: {error}");
                quarantine_settings_file(&backup);
                None
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            crate::diagnostic_log!("Ayar yedeği okunamadı: {error}");
            None
        }
    }
}

fn quarantine_settings_file(path: &Path) {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("settings");
    let quarantine = path.with_file_name(format!("{name}.corrupt-{timestamp}"));
    if let Err(error) = fs::rename(path, &quarantine) {
        crate::diagnostic_log!("Bozuk ayar dosyası karantinaya alınamadı: {error}");
    }
}

fn backup_settings_if_valid(path: &Path) {
    let Ok(bytes) = fs::read(path) else {
        return;
    };
    if serde_json::from_slice::<AppSettings>(&bytes).is_err() {
        return;
    }
    let backup = path.with_extension("json.bak");
    let temp = path.with_extension("json.bak.tmp");
    if let Err(error) = fs::copy(path, &temp) {
        crate::diagnostic_log!("Ayar dosyası geçici yedeğe kopyalanamadı: {error}");
        return;
    }
    if let Err(error) = replace_settings_file(&temp, &backup) {
        let _ = fs::remove_file(&temp);
        crate::diagnostic_log!("Ayar yedeği atomik olarak güncellenemedi: {error}");
    }
}

fn deduplicate_shortcut_profiles(profiles: &mut [ShortcutProfile]) {
    for index in 0..profiles.len() {
        let duplicate = profiles[..index].iter().any(|previous| {
            shortcut_conflicts(
                &profiles[index].key,
                profiles[index].modifiers,
                &previous.key,
                previous.modifiers,
            )
        });
        if duplicate {
            profiles[index].key = "Disabled".into();
            profiles[index].modifiers = 0;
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
        download_concurrency,
        speed_limit,
        sound_success,
        sound_failure,
        theme,
        launch_at_startup,
        check_updates_on_startup,
    } = form;
    if !(1..=32).contains(&download_concurrency) {
        ui.set_settings_status(localized(
            ui,
            "Eşzamanlı indirme sayısı 1 ile 32 arasında olmalı.",
            "Simultaneous downloads must be between 1 and 32.",
        ));
        return false;
    }
    if !(0..=1_048_576).contains(&speed_limit) {
        ui.set_settings_status(localized(
            ui,
            "Hız sınırı 0 ile 1.048.576 KiB/sn arasında olmalı (0 = sınırsız).",
            "Speed limit must be between 0 and 1,048,576 KiB/s (0 = unlimited).",
        ));
        return false;
    }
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
    let shortcut_modifiers = shortcut_modifiers.clamp(0, 31) as u8;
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

    let profiles = vec![
        ShortcutProfile {
            name: "Default".into(),
            key: shortcut_key.clone(),
            modifiers: shortcut_modifiers,
        },
        ShortcutProfile {
            name: "Profile 2".into(),
            key: "Disabled".into(),
            modifiers: 0,
        },
        ShortcutProfile {
            name: "Profile 3".into(),
            key: "Disabled".into(),
            modifiers: 0,
        },
    ];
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
        download_concurrency: download_concurrency_value(download_concurrency),
        speed_limit_kib: speed_limit.clamp(0, 1_048_576) as u32,
        sound_success: sound_success > 0,
        sound_failure: sound_failure > 0,
        theme: if theme == 1 { "light" } else { "dark" }.into(),
        accent: "blue".into(),
        layout_mode: "auto".into(),
        shortcut_profiles: profiles,
        active_shortcut_profile: 0,
        launch_at_startup,
        check_updates_on_startup,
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
    let temp = path.with_extension("json.tmp");
    if let Err(error) = fs::write(&temp, serialized) {
        ui.set_settings_status(
            format!(
                "{}: {error}",
                localized(
                    ui,
                    "Geçici ayar dosyası yazılamadı",
                    "Could not write temporary settings"
                )
            )
            .into(),
        );
        return false;
    }
    backup_settings_if_valid(&path);
    if let Err(error) = replace_settings_file(&temp, &path) {
        let _ = fs::remove_file(&temp);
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
    let startup_status = crate::startup::sync_registration(settings.launch_at_startup);
    let startup_error = startup_status.as_ref().err().map(ToString::to_string);
    with_state(|state| state.startup_registration_error = startup_error.clone());
    if let Some(error) = startup_error {
        crate::diagnostic_log!("Windows başlangıç kaydı güncellenemedi: {error}");
        ui.set_settings_status(
            format!(
                "{}: {error}",
                localized(
                    ui,
                    "Ayarlar kaydedildi ancak Windows başlangıç kaydı güncellenemedi",
                    "Settings saved, but the Windows startup entry could not be updated"
                )
            )
            .into(),
        );
    } else {
        ui.set_settings_status(localized(ui, "Ayarlar kaydedildi.", "Settings saved."));
    }
    true
}

fn replace_settings_file(temp: &Path, destination: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = destination
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect();
        let moved = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if moved == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        fs::rename(temp, destination)
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkey::{MOD_CONTROL, MOD_DOUBLE_TAP, MOD_SHIFT};

    #[test]
    fn right_ctrl_shortcut_survives_settings_serialization_roundtrip() {
        let settings = AppSettings {
            shortcut_key: "RightCtrl".into(),
            shortcut_modifiers: 0,
            ..AppSettings::default()
        };

        let encoded = serde_json::to_vec(&settings).unwrap();
        let restored: AppSettings = serde_json::from_slice(&encoded).unwrap();

        assert_eq!(restored.shortcut_key, "RightCtrl");
        assert_eq!(restored.shortcut_modifiers, 0);
    }

    #[test]
    fn double_press_and_modifier_combinations_survive_settings_roundtrip() {
        let settings = AppSettings {
            shortcut_key: "K".into(),
            shortcut_modifiers: MOD_CONTROL | MOD_SHIFT | MOD_DOUBLE_TAP,
            ..AppSettings::default()
        };
        let encoded = serde_json::to_vec(&settings).unwrap();
        let restored: AppSettings = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(restored.shortcut_key, "K");
        assert_eq!(
            restored.shortcut_modifiers,
            MOD_CONTROL | MOD_SHIFT | MOD_DOUBLE_TAP
        );
    }

    #[test]
    fn legacy_double_alt_settings_remain_compatible() {
        let settings: AppSettings =
            serde_json::from_str(r#"{"shortcut_key":"DoubleAlt","shortcut_modifiers":0}"#).unwrap();
        assert_eq!(settings.shortcut_key, "DoubleAlt");
        assert_eq!(settings.shortcut_modifiers, 0);
        assert_eq!(settings.download_concurrency, 2);
        assert_eq!(settings.speed_limit_kib, 0);
        assert!(!settings.sound_success);
        assert_eq!(settings.shortcut_profiles.len(), 3);
        assert!(!settings.launch_at_startup);
        assert!(!settings.check_updates_on_startup);
    }

    #[test]
    fn startup_preferences_are_opt_in_and_survive_settings_roundtrip() {
        let defaults = AppSettings::default();
        assert!(!defaults.launch_at_startup);
        assert!(!defaults.check_updates_on_startup);

        let settings = AppSettings {
            launch_at_startup: true,
            check_updates_on_startup: true,
            ..defaults
        };
        let encoded = serde_json::to_vec(&settings).unwrap();
        let restored: AppSettings = serde_json::from_slice(&encoded).unwrap();
        assert!(restored.launch_at_startup);
        assert!(restored.check_updates_on_startup);
    }

    #[test]
    fn removed_preferences_and_legacy_shortcut_profiles_migrate_to_simple_defaults() {
        let legacy = AppSettings {
            shortcut_key: "A".into(),
            shortcut_modifiers: 0,
            active_shortcut_profile: 1,
            accent: "orange".into(),
            layout_mode: "wide".into(),
            shortcut_profiles: vec![
                ShortcutProfile {
                    name: "Default".into(),
                    key: "A".into(),
                    modifiers: 0,
                },
                ShortcutProfile {
                    name: "Profile 2".into(),
                    key: "K".into(),
                    modifiers: MOD_CONTROL,
                },
                ShortcutProfile {
                    name: "Profile 3".into(),
                    key: "B".into(),
                    modifiers: 0,
                },
            ],
            ..AppSettings::default()
        };

        let migrated = normalize_settings(legacy);
        assert_eq!(migrated.shortcut_key, "K");
        assert_eq!(migrated.shortcut_modifiers, MOD_CONTROL);
        assert_eq!(migrated.active_shortcut_profile, 0);
        assert_eq!(migrated.shortcut_profiles[0].name, "Default");
        assert_eq!(migrated.shortcut_profiles[0].key, "K");
        assert_eq!(migrated.shortcut_profiles[1].key, "Disabled");
        assert_eq!(migrated.shortcut_profiles[2].key, "Disabled");
        assert_eq!(migrated.accent, "blue");
        assert_eq!(migrated.layout_mode, "auto");
    }

    #[test]
    fn download_concurrency_text_accepts_user_values_and_bounds_them() {
        assert_eq!(download_concurrency_value(1), 1);
        assert_eq!(download_concurrency_value(17), 17);
        assert_eq!(download_concurrency_value(32), 32);
        assert_eq!(download_concurrency_value(-1), 1);
        assert_eq!(download_concurrency_value(33), 32);
    }

    #[test]
    fn new_settings_and_shortcut_profiles_survive_serialization_roundtrip() {
        let mut profiles = AppSettings::default().shortcut_profiles;
        profiles[1].key = "RightCtrl".into();
        let settings = AppSettings {
            download_concurrency: 4,
            speed_limit_kib: 1024,
            sound_success: true,
            theme: "light".into(),
            accent: "purple".into(),
            layout_mode: "wide".into(),
            active_shortcut_profile: 1,
            shortcut_profiles: profiles,
            ..AppSettings::default()
        };

        let encoded = serde_json::to_vec(&settings).unwrap();
        let restored: AppSettings = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(restored.download_concurrency, 4);
        assert_eq!(restored.speed_limit_kib, 1024);
        assert!(restored.sound_success);
        assert_eq!(restored.theme, "light");
        assert_eq!(restored.accent, "purple");
        assert_eq!(restored.layout_mode, "wide");
        assert_eq!(restored.active_shortcut_profile, 1);
        assert_eq!(restored.shortcut_profiles[1].key, "RightCtrl");
    }

    #[test]
    fn default_profiles_do_not_share_the_same_global_shortcut() {
        let settings = AppSettings::default();
        assert_eq!(settings.shortcut_profiles[0].key, "DoubleAlt");
        assert_eq!(settings.shortcut_profiles[1].key, "Disabled");
        assert_eq!(settings.shortcut_profiles[2].key, "Disabled");
    }

    #[test]
    fn duplicate_legacy_profiles_are_safely_disabled_during_migration() {
        let json = r#"{
            "shortcut_key":"K",
            "shortcut_profiles":[
                {"name":"Default","key":"K","modifiers":1},
                {"name":"Profile 2","key":"K","modifiers":1},
                {"name":"Profile 3","key":"DoubleAlt","modifiers":0}
            ]
        }"#;
        let restored: AppSettings = serde_json::from_str(json).unwrap();
        let mut profiles = restored.shortcut_profiles;
        deduplicate_shortcut_profiles(&mut profiles);
        assert_eq!(profiles[0].key, "K");
        assert_eq!(profiles[1].key, "Disabled");
        assert_eq!(profiles[2].key, "DoubleAlt");
    }

    #[test]
    fn disabled_shortcut_survives_settings_serialization_roundtrip() {
        let settings = AppSettings {
            shortcut_key: "Disabled".into(),
            shortcut_modifiers: 0,
            ..AppSettings::default()
        };
        let encoded = serde_json::to_vec(&settings).unwrap();
        let restored: AppSettings = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(restored.shortcut_key, "Disabled");
        assert_eq!(restored.shortcut_modifiers, 0);
    }

    #[test]
    fn settings_replacement_is_atomic_and_preserves_existing_file_on_failure() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("alt2-settings-{}-{unique}", std::process::id()));
        fs::create_dir_all(&directory).unwrap();
        let destination = directory.join("settings.json");
        let temp = directory.join("settings.json.tmp");

        fs::write(&destination, b"old-settings").unwrap();
        fs::write(&temp, b"new-settings").unwrap();
        replace_settings_file(&temp, &destination).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"new-settings");

        let missing_temp = directory.join("missing.tmp");
        assert!(replace_settings_file(&missing_temp, &destination).is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"new-settings");
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn corrupt_settings_are_quarantined_and_a_valid_backup_is_used() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-settings-recovery-{unique}"));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("settings.json");
        let backup = path.with_extension("json.bak");
        let expected = AppSettings {
            shortcut_key: "RightCtrl".into(),
            ..AppSettings::default()
        };
        fs::write(&path, b"{ not valid json").unwrap();
        fs::write(&backup, serde_json::to_vec(&expected).unwrap()).unwrap();

        let restored = read_settings_with_backup(&path).unwrap();

        assert_eq!(restored.shortcut_key, "RightCtrl");
        assert!(!path.exists());
        assert!(fs::read_dir(&directory)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().contains(".corrupt-")));
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn invalid_settings_do_not_overwrite_the_last_known_good_backup() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-settings-backup-{unique}"));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("settings.json");
        let backup = path.with_extension("json.bak");
        fs::write(&path, b"corrupt settings").unwrap();
        fs::write(&backup, b"known-good backup").unwrap();

        backup_settings_if_valid(&path);

        assert_eq!(fs::read(&backup).unwrap(), b"known-good backup");
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn invalid_settings_and_backup_are_both_quarantined_before_default_fallback() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-settings-corrupt-{unique}"));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("settings.json");
        let backup = path.with_extension("json.bak");
        fs::write(&path, b"corrupt primary").unwrap();
        fs::write(&backup, b"corrupt backup").unwrap();

        assert!(read_settings_with_backup(&path).is_none());
        assert!(!path.exists());
        assert!(!backup.exists());
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
        let _ = fs::remove_dir_all(directory);
    }

    #[test]
    fn valid_settings_are_copied_to_an_atomic_last_known_good_backup() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("alt2-settings-good-{unique}"));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("settings.json");
        let settings = AppSettings {
            shortcut_key: "K".into(),
            ..AppSettings::default()
        };
        fs::write(&path, serde_json::to_vec(&settings).unwrap()).unwrap();

        backup_settings_if_valid(&path);

        let backup: AppSettings =
            serde_json::from_slice(&fs::read(path.with_extension("json.bak")).unwrap()).unwrap();
        assert_eq!(backup.shortcut_key, "K");
        assert!(!path.with_extension("json.bak.tmp").exists());
        let _ = fs::remove_dir_all(directory);
    }
}
