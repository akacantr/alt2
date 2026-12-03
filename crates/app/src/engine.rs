use super::*;

pub(super) fn check_engine_updates(ui: &BarWindow, _rt: &Handle, yt: &YtDlp) {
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
        "Kurulu araçlar için güncellemeler denetleniyor...",
        "Checking installed tools for updates...",
    ));
    ui.set_engine_operation_in_progress(true);
    let english = ui.get_ui_language() == 1;
    let yt = resolve_ytdlp(yt);
    let weak = ui.as_weak();
    // Keep dependency checks off the app's single-worker runtime so active
    // downloads cannot indefinitely delay this settings operation.
    let runtime_error_weak = weak.clone();
    let spawn_error_weak = weak.clone();
    let check_task = async move {
        // Run independent publisher checks together so one slow source cannot
        // block the other dependency version probes.
        let (yt_update_available, ffmpeg_update_available, deno_update_available) = tokio::join!(
            async {
                if find_tool_binary("yt-dlp").is_some() {
                    check_ytdlp_update(&yt).await
                } else {
                    Ok(false)
                }
            },
            async {
                if let Some(binary) = find_tool_binary("ffmpeg") {
                    check_ffmpeg_update(&binary).await
                } else {
                    Ok(false)
                }
            },
            async {
                if let Some(binary) = find_tool_binary("deno") {
                    check_deno_update(&binary).await
                } else {
                    Ok(false)
                }
            }
        );
        let mut available_ids = Vec::new();
        let mut labels = Vec::new();
        let mut errors = Vec::new();
        for (result, id, label) in [
            (yt_update_available, "yt-dlp.self", "yt-dlp"),
            (ffmpeg_update_available, "Gyan.FFmpeg.Essentials", "FFmpeg"),
            (deno_update_available, "DenoLand.Deno", "Deno"),
        ] {
            match result {
                Ok(true) => {
                    available_ids.push(id);
                    labels.push(label);
                }
                Ok(false) => {}
                Err(error) => errors.push(format!("{label}: {error}")),
            }
        }
        let mut status = if labels.is_empty() {
            if english {
                "No updates found for supported tools.".to_string()
            } else {
                "Desteklenen araçlar için güncelleme bulunamadı.".to_string()
            }
        } else if english {
            format!(
                "Updates available: {}. Choose Update to install.",
                labels.join(", ")
            )
        } else {
            format!(
                "Güncelleme mevcut: {}. Kurmak için Güncelle'yi seçin.",
                labels.join(", ")
            )
        };
        if !errors.is_empty() {
            status.push_str(" · ");
            status.push_str(&errors.join(" · "));
        }
        let has_update = |id: &str| available_ids.contains(&id);
        let available_ids = available_ids.join(";");
        let yt_dlp_update = has_update("yt-dlp.self");
        let ffmpeg_update = has_update("Gyan.FFmpeg.Essentials");
        let deno_update = has_update("DenoLand.Deno");
        let node_update = has_update("OpenJS.NodeJS.LTS");
        if let Err(error) = weak.upgrade_in_event_loop(move |ui| {
            with_state(|s| s.engine_operation_in_progress = false);
            ui.set_engine_operation_in_progress(false);
            ui.set_available_engine_updates(available_ids.into());
            ui.set_yt_dlp_update_available(yt_dlp_update);
            ui.set_ffmpeg_update_available(ffmpeg_update);
            ui.set_deno_update_available(deno_update);
            ui.set_node_update_available(node_update);
            ui.set_settings_status(status.into());
        }) {
            crate::diagnostic_log!("Güncelleme sonucu arayüze aktarılamadı: {error}");
        }
    };
    if let Err(error) = std::thread::Builder::new()
        .name("alt2-component-update-check".into())
        .spawn(move || {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(check_task),
                Err(error) => {
                    let message = format!("Could not start update checker: {error}");
                    let _ = runtime_error_weak.upgrade_in_event_loop(move |ui| {
                        with_state(|state| state.engine_operation_in_progress = false);
                        ui.set_engine_operation_in_progress(false);
                        ui.set_settings_status(message.into());
                    });
                }
            }
        })
    {
        with_state(|state| state.engine_operation_in_progress = false);
        let message = format!("Could not start update checker: {error}");
        let _ = spawn_error_weak.upgrade_in_event_loop(move |ui| {
            ui.set_engine_operation_in_progress(false);
            ui.set_settings_status(message.into());
        });
    }
}

pub(super) fn update_available_engines(
    ui: &BarWindow,
    rt: &Handle,
    _yt_base: &YtDlp,
    package_ids: &str,
) {
    if package_ids.trim().is_empty() {
        ui.set_settings_status(localized(
            ui,
            "Önce güncelleme denetimi yapın.",
            "Check for updates first.",
        ));
        return;
    }
    if ui.get_mode() == BarMode::Loading || with_state(|s| has_active_downloads(&s.downloads)) {
        ui.set_settings_status(localized(
            ui,
            "Güncellemeden önce devam eden işleri bitirin.",
            "Finish active work before updating.",
        ));
        return;
    }
    if with_state(|s| {
        let running = s.engine_operation_in_progress;
        s.engine_operation_in_progress = true;
        running
    }) {
        return;
    }
    ui.set_engine_operation_in_progress(true);
    ui.set_settings_status(localized(
        ui,
        "Seçilen araçlar güncelleniyor...",
        "Updating selected tools...",
    ));
    let ids = package_ids
        .split(';')
        .filter(|id| {
            matches!(
                *id,
                "yt-dlp.self" | "Gyan.FFmpeg.Essentials" | "DenoLand.Deno"
            )
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let english = ui.get_ui_language() == 1;
    let weak = ui.as_weak();
    rt.spawn(async move {
        let mut results = Vec::new();
        for id in ids {
            let kind = match id.as_str() {
                "yt-dlp.self" => "yt-dlp",
                "Gyan.FFmpeg.Essentials" => "ffmpeg",
                "DenoLand.Deno" => "deno",
                _ => continue,
            };
            let result = crate::dependencies::install(kind).await;
            let label = match id.as_str() {
                "yt-dlp.self" => "yt-dlp",
                "Gyan.FFmpeg.Essentials" => "FFmpeg",
                "DenoLand.Deno" => "Deno",
                _ => "Node.js",
            };
            results.push(match result {
                Ok(()) => format!(
                    "{label}: {}",
                    if english {
                        "updated and verified"
                    } else {
                        "güncellendi ve doğrulandı"
                    }
                ),
                Err(error) => format!("{label}: {error}"),
            });
        }
        let status = results.join(" · ");
        if let Err(error) = weak.upgrade_in_event_loop(move |ui| {
            with_state(|s| s.engine_operation_in_progress = false);
            ui.set_engine_operation_in_progress(false);
            ui.set_available_engine_updates(SharedString::default());
            ui.set_settings_status(status.into());
            ui.set_yt_dlp_installed(find_tool_binary("yt-dlp").is_some());
            ui.set_ffmpeg_installed(find_tool_binary("ffmpeg").is_some());
            let deno_installed = find_tool_binary("deno").is_some();
            let node_installed = find_tool_binary_on_path("node").is_some();
            ui.set_deno_installed(deno_installed);
            ui.set_node_installed(node_installed);
            ui.set_js_runtime_installed(deno_installed || node_installed);
            ui.set_yt_dlp_update_available(false);
            ui.set_ffmpeg_update_available(false);
            ui.set_deno_update_available(false);
            ui.set_node_update_available(false);
        }) {
            crate::diagnostic_log!("Güncelleme sonucu arayüze aktarılamadı: {error}");
        }
    });
}

async fn check_ytdlp_update(yt: &YtDlp) -> Result<bool, String> {
    let local = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new(&yt.bin)
            .arg("--version")
            .creation_flags(0x0800_0000)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "local version check timed out".to_string())?
    .map_err(|error| error.to_string())?;
    if !local.status.success() {
        return Err("could not read installed version".to_string());
    }
    let installed = String::from_utf8_lossy(&local.stdout).trim().to_string();
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("Alt2-Update-Checker")
        .build()
        .map_err(|error| error.to_string())?
        .get("https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest")
        .send()
        .await
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    let release: serde_json::Value = response.json().await.map_err(|error| error.to_string())?;
    let latest = release["tag_name"]
        .as_str()
        .ok_or_else(|| "latest release version was missing".to_string())?;
    let installed = semver::Version::parse(&installed)
        .map_err(|_| format!("unrecognized installed version: {installed}"))?;
    let latest = semver::Version::parse(latest.trim_start_matches('v'))
        .map_err(|_| "unrecognized latest release version".to_string())?;
    Ok(latest > installed)
}

fn parse_version_token(value: &str) -> Result<semver::Version, String> {
    let token = value
        .split_whitespace()
        .next()
        .ok_or_else(|| "version string was empty".to_string())?;
    let stable = token
        .trim_start_matches('v')
        .split('-')
        .next()
        .unwrap_or(token);
    let normalized = match stable.matches('.').count() {
        0 => format!("{stable}.0.0"),
        1 => format!("{stable}.0"),
        _ => stable.to_string(),
    };
    semver::Version::parse(&normalized).map_err(|_| format!("unrecognized version: {token}"))
}

async fn check_deno_update(binary: &Path) -> Result<bool, String> {
    let local = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new(binary)
            .arg("--version")
            .creation_flags(0x0800_0000)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "local Deno version check timed out".to_string())?
    .map_err(|error| error.to_string())?;
    if !local.status.success() {
        return Err("could not read installed Deno version".to_string());
    }
    let installed_text = String::from_utf8_lossy(&local.stdout);
    let installed = parse_version_token(
        installed_text
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .ok_or_else(|| "installed Deno version was missing".to_string())?,
    )?;
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("Alt2-Update-Checker")
        .build()
        .map_err(|error| error.to_string())?
        .get("https://api.github.com/repos/denoland/deno/releases/latest")
        .send()
        .await
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    let release: serde_json::Value = response.json().await.map_err(|error| error.to_string())?;
    let latest = release["tag_name"]
        .as_str()
        .ok_or_else(|| "latest Deno release version was missing".to_string())?;
    Ok(parse_version_token(latest)? > installed)
}

async fn check_ffmpeg_update(binary: &Path) -> Result<bool, String> {
    let local = tokio::time::timeout(
        Duration::from_secs(10),
        Command::new(binary)
            .arg("-version")
            .creation_flags(0x0800_0000)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| "local FFmpeg version check timed out".to_string())?
    .map_err(|error| error.to_string())?;
    if !local.status.success() {
        return Err("could not read installed FFmpeg version".to_string());
    }
    let local_text = String::from_utf8_lossy(&local.stdout);
    let installed = local_text
        .lines()
        .next()
        .and_then(|line| line.split_once("version ").map(|(_, version)| version))
        .ok_or_else(|| "installed FFmpeg version was missing".to_string())?;
    let installed = parse_version_token(installed)?;
    let latest_text = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("Alt2-Update-Checker")
        .build()
        .map_err(|error| error.to_string())?
        .get("https://www.gyan.dev/ffmpeg/builds/release-version")
        .send()
        .await
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?
        .text()
        .await
        .map_err(|error| error.to_string())?;
    Ok(parse_version_token(latest_text.trim())? > installed)
}

#[derive(Clone, Copy)]
pub(super) enum InstallableEngine {
    YtDlp,
    Ffmpeg,
    Deno,
}

impl InstallableEngine {
    fn label(self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp",
            Self::Ffmpeg => "FFmpeg",
            Self::Deno => "Deno",
        }
    }
}

pub(super) fn install_engine(ui: &BarWindow, rt: &Handle, engine: InstallableEngine) {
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
    let kind = match engine {
        InstallableEngine::YtDlp => "yt-dlp",
        InstallableEngine::Ffmpeg => "ffmpeg",
        InstallableEngine::Deno => "deno",
    };
    let kind = kind.to_string();
    let label = engine.label().to_string();
    rt.spawn(async move {
        let result = crate::dependencies::install(&kind).await;
        if let Err(error) = &result {
            crate::diagnostic_log!("{error}");
        }

        let ytdlp_installed = find_tool_binary("yt-dlp").is_some();
        let ffmpeg_installed = find_tool_binary("ffmpeg").is_some();
        let js_runtime_installed =
            find_tool_binary("deno").is_some() || find_tool_binary_on_path("node").is_some();
        let status = match result {
            Ok(()) if english => {
                format!("{} installed and verified in the Alt2 user folder.", label)
            }
            Ok(()) => format!("{} doğrulandı ve Alt2 kullanıcı klasörüne kuruldu.", label),
            Err(error) => error,
        };
        if let Err(error) = weak.upgrade_in_event_loop(move |ui| {
            with_state(|s| s.engine_operation_in_progress = false);
            ui.set_engine_operation_in_progress(false);
            ui.set_yt_dlp_installed(ytdlp_installed);
            ui.set_ffmpeg_installed(ffmpeg_installed);
            ui.set_js_runtime_installed(js_runtime_installed);
            ui.set_settings_status(status.into());
        }) {
            crate::diagnostic_log!("Motor kurulum sonucu arayüze aktarılamadı: {error}");
        }
    });
}

pub(super) fn resolve_ytdlp(base: &YtDlp) -> YtDlp {
    let mut resolved = base.clone();
    if let Some(path) = find_tool_binary("yt-dlp") {
        resolved.bin = path;
    }
    resolved.ffmpeg = find_tool_binary("ffmpeg");
    resolved.js_runtime = find_tool_binary("deno");
    resolved
}

pub(super) fn find_tool_binary(name: &str) -> Option<PathBuf> {
    find_tool_binary_in(
        name,
        std::env::var_os("LOCALAPPDATA").as_deref().map(Path::new),
        std::env::var_os("USERPROFILE").as_deref().map(Path::new),
        std::env::var_os("ProgramFiles").as_deref().map(Path::new),
        std::env::var_os("PATH").as_deref(),
    )
}

pub(super) fn find_tool_binary_on_path(name: &str) -> Option<PathBuf> {
    find_tool_binary_on_path_in(name, std::env::var_os("PATH").as_deref())
}

fn find_tool_binary_on_path_in(name: &str, path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let executable = format!("{name}.exe");
    std::env::split_paths(path?)
        .map(|directory| directory.join(&executable))
        .find(|candidate| is_pe_executable(candidate))
}

fn find_tool_binary_in(
    name: &str,
    local_app_data: Option<&Path>,
    user_profile: Option<&Path>,
    program_files: Option<&Path>,
    path: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let executable = format!("{name}.exe");
    let mut search_directories = Vec::new();

    if let Some(local_app_data) = local_app_data {
        search_directories.push(local_app_data.join("alt2").join("bin"));
        search_directories.push(
            local_app_data
                .join("Microsoft")
                .join("WinGet")
                .join("Links"),
        );
    }
    if let Some(user_profile) = user_profile {
        match name {
            "deno" => search_directories.push(user_profile.join(".deno").join("bin")),
            "node" => search_directories.push(
                user_profile
                    .join("AppData")
                    .join("Local")
                    .join("Programs")
                    .join("nodejs"),
            ),
            _ => {}
        }
    }
    if let Some(program_files) = program_files {
        search_directories.push(program_files.join("WinGet").join("Links"));
        if name == "node" {
            search_directories.push(program_files.join("nodejs"));
        }
    }
    if let Some(path) = path {
        search_directories.extend(std::env::split_paths(path));
    }

    for directory in search_directories {
        let candidate = directory.join(&executable);
        if is_pe_executable(&candidate) {
            return Some(candidate);
        }
    }

    let package_prefix = match name {
        "yt-dlp" => "yt-dlp.yt-dlp_",
        "ffmpeg" => "gyan.ffmpeg.essentials_",
        "deno" => "denoland.deno_",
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
    if let Some(program_files) = program_files {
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

pub(super) fn find_named_executable(
    root: &Path,
    executable: &str,
    depth: usize,
) -> Option<PathBuf> {
    let candidate = root.join(executable);
    if is_pe_executable(&candidate) {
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

fn is_pe_executable(path: &Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut header = [0_u8; 64];
    if file.read_exact(&mut header).is_err() || &header[..2] != b"MZ" {
        return false;
    }
    let pe_offset = u32::from_le_bytes(header[0x3c..0x40].try_into().unwrap()) as u64;
    if file.seek(SeekFrom::Start(pe_offset)).is_err() {
        return false;
    }
    let mut signature = [0_u8; 4];
    file.read_exact(&mut signature).is_ok() && signature == *b"PE\0\0"
}

#[cfg(test)]
mod tests {
    use super::{
        find_named_executable, find_tool_binary_in, find_tool_binary_on_path_in,
        parse_version_token,
    };
    use std::ffi::OsStr;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root() -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("alt2-engine-path-{}-{unique}", std::process::id()))
    }

    #[test]
    fn publisher_version_parser_handles_tags_and_build_suffixes() {
        assert_eq!(
            parse_version_token("v2.9.8").unwrap(),
            semver::Version::new(2, 9, 8)
        );
        assert_eq!(
            parse_version_token("9.0.2-full_build-www.gyan.dev").unwrap(),
            semver::Version::new(9, 0, 2)
        );
        assert_eq!(
            parse_version_token("9.1").unwrap(),
            semver::Version::new(9, 1, 0)
        );
        assert!(parse_version_token("not-a-version").is_err());
    }

    fn write_pe(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = vec![0_u8; 128];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&64_u32.to_le_bytes());
        bytes[64..68].copy_from_slice(b"PE\0\0");
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn tool_discovery_ignores_invalid_named_files_and_continues_to_valid_path_entry() {
        let root = temp_root();
        let local = root.join("local");
        let path_dir = root.join("path");
        let invalid = local.join("alt2/bin/yt-dlp.exe");
        fs::create_dir_all(invalid.parent().unwrap()).unwrap();
        fs::write(&invalid, b"not a PE executable").unwrap();
        let valid = path_dir.join("yt-dlp.exe");
        write_pe(&valid);

        let path = std::env::join_paths([path_dir.as_path()]).unwrap();
        assert_eq!(
            find_tool_binary_in("yt-dlp", Some(&local), None, None, Some(&path)),
            Some(valid)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tool_discovery_uses_portable_bin_before_path_and_tolerates_missing_environment_paths() {
        let root = temp_root();
        let local = root.join("local");
        let portable = local.join("alt2/bin/ffmpeg.exe");
        let path_binary = root.join("path/ffmpeg.exe");
        write_pe(&portable);
        write_pe(&path_binary);
        let path = std::env::join_paths([path_binary.parent().unwrap()]).unwrap();

        assert_eq!(
            find_tool_binary_in("ffmpeg", Some(&local), None, None, Some(&path)),
            Some(portable)
        );
        assert!(find_tool_binary_in("deno", None, None, None, Some(OsStr::new("<>"))).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn node_runtime_is_only_reported_when_available_on_the_inherited_path() {
        let root = temp_root();
        let profile_only = root.join("profile/AppData/Local/Programs/nodejs/node.exe");
        let path_node = root.join("path/node.exe");
        write_pe(&profile_only);
        write_pe(&path_node);

        let path = std::env::join_paths([path_node.parent().unwrap()]).unwrap();
        assert!(find_tool_binary_on_path_in("node", None).is_none());
        assert!(find_tool_binary_on_path_in("node", Some(&path)).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn package_lookup_rejects_non_executable_files_with_the_expected_name() {
        let root = temp_root();
        let nested = root.join("package/bin/ffmpeg.exe");
        fs::create_dir_all(nested.parent().unwrap()).unwrap();
        fs::write(&nested, b"a placeholder file").unwrap();
        assert!(find_named_executable(&root, "ffmpeg.exe", 3).is_none());
        write_pe(&nested);
        assert_eq!(find_named_executable(&root, "ffmpeg.exe", 3), Some(nested));
        fs::remove_dir_all(root).unwrap();
    }
}
