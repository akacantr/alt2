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
        // Run the independent GitHub and WinGet checks together. Previously
        // yt-dlp's network probe completed before WinGet even started, making
        // the UI appear frozen for the sum of both timeouts.
        let (yt_update_available, check) = tokio::join!(
            async {
                if find_tool_binary("yt-dlp").is_some() {
                    check_ytdlp_update(&yt).await
                } else {
                    Ok(false)
                }
            },
            async {
                tokio::time::timeout(
                    Duration::from_secs(20),
                    Command::new("winget")
                        .args(["upgrade", "--source", "winget", "--disable-interactivity"])
                        .creation_flags(0x0800_0000)
                        .kill_on_drop(true)
                        .output(),
                )
                .await
            }
        );
        let tracked = [
            ("Gyan.FFmpeg.Essentials", "FFmpeg"),
            ("DenoLand.Deno", "Deno"),
            ("OpenJS.NodeJS.LTS", "Node.js"),
        ];
        let (mut available_ids, mut status) = match check {
            Ok(Ok(output)) if output.status.success() => {
                let listing = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                let mut available = supported_updates_from_winget_listing(&listing)
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                if matches!(yt_update_available, Ok(true)) {
                    available.push("yt-dlp.self".to_string());
                }
                let labels = tracked
                    .iter()
                    .filter(|(id, _)| available.iter().any(|available_id| available_id == id))
                    .map(|(_, label)| *label)
                    .chain(
                        available
                            .iter()
                            .filter(|id| id.as_str() == "yt-dlp.self")
                            .map(|_| "yt-dlp"),
                    )
                    .collect::<Vec<_>>();
                let status = if labels.is_empty() {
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
                let status = match &yt_update_available {
                    Err(error) => format!("{status} · yt-dlp: {error}"),
                    _ => status,
                };
                (available.join(";"), status)
            }
            Ok(Ok(output)) => {
                let details = short_output(&format!(
                    "{} {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ));
                (
                    String::new(),
                    if details.is_empty() {
                        format!("WinGet exited with {}", output.status)
                    } else {
                        details
                    },
                )
            }
            Ok(Err(error)) => (
                String::new(),
                format!(
                    "{}: {error}",
                    if english {
                        "Could not start WinGet"
                    } else {
                        "WinGet başlatılamadı"
                    }
                ),
            ),
            Err(_) => (
                String::new(),
                if english {
                    "Update check timed out after 20 seconds.".to_string()
                } else {
                    "Güncelleme denetimi 20 saniyede zaman aşımına uğradı.".to_string()
                },
            ),
        };
        if matches!(yt_update_available, Ok(true))
            && !available_ids.split(';').any(|id| id == "yt-dlp.self")
        {
            if !available_ids.is_empty() {
                available_ids.push(';');
            }
            available_ids.push_str("yt-dlp.self");
            status.push_str(if english {
                " · yt-dlp update available"
            } else {
                " · yt-dlp güncellemesi mevcut"
            });
        }
        let has_update = |id: &str| available_ids.split(';').any(|value| value == id);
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
    yt_base: &YtDlp,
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
                "yt-dlp.self" | "Gyan.FFmpeg.Essentials" | "DenoLand.Deno" | "OpenJS.NodeJS.LTS"
            )
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let english = ui.get_ui_language() == 1;
    let yt_base = yt_base.clone();
    let weak = ui.as_weak();
    rt.spawn(async move {
        let mut results = Vec::new();
        for id in ids {
            let result = if id == "yt-dlp.self" {
                let yt = resolve_ytdlp(&yt_base);
                match yt.update().await {
                    Ok(output) => Ok(if output.is_empty() {
                        "updated".to_string()
                    } else {
                        short_output(&output)
                    }),
                    Err(error) => Err(error.to_string()),
                }
            } else {
                tokio::time::timeout(
                    Duration::from_secs(120),
                    Command::new("winget")
                        .args([
                            "upgrade",
                            "--id",
                            &id,
                            "--exact",
                            "--source",
                            "winget",
                            "--accept-source-agreements",
                            "--accept-package-agreements",
                            "--silent",
                            "--disable-interactivity",
                        ])
                        .creation_flags(0x0800_0000)
                        .kill_on_drop(true)
                        .output(),
                )
                .await
                .map_err(|_| "update timed out".to_string())
                .and_then(|result| result.map_err(|error| error.to_string()))
                .and_then(|output| {
                    if output.status.success() {
                        Ok(short_output(&String::from_utf8_lossy(&output.stdout)))
                    } else {
                        Err(short_output(&format!(
                            "{} {}",
                            String::from_utf8_lossy(&output.stdout),
                            String::from_utf8_lossy(&output.stderr)
                        )))
                    }
                })
            };
            let label = match id.as_str() {
                "yt-dlp.self" => "yt-dlp",
                "Gyan.FFmpeg.Essentials" => "FFmpeg",
                "DenoLand.Deno" => "Deno",
                _ => "Node.js",
            };
            results.push(match result {
                Ok(details) => format!(
                    "{label}: {}",
                    if details.is_empty() {
                        if english {
                            "updated".to_string()
                        } else {
                            "güncellendi".to_string()
                        }
                    } else {
                        details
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

fn supported_updates_from_winget_listing(listing: &str) -> Vec<&'static str> {
    const SUPPORTED: [&str; 3] = [
        "Gyan.FFmpeg.Essentials",
        "DenoLand.Deno",
        "OpenJS.NodeJS.LTS",
    ];
    let listing = listing.to_ascii_lowercase();
    SUPPORTED
        .into_iter()
        .filter(|package_id| listing.contains(&package_id.to_ascii_lowercase()))
        .collect()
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

#[derive(Clone, Copy)]
pub(super) enum InstallableEngine {
    YtDlp,
    Ffmpeg,
    Deno,
}

impl InstallableEngine {
    fn package_id(self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp.yt-dlp",
            Self::Ffmpeg => "Gyan.FFmpeg.Essentials",
            Self::Deno => "DenoLand.Deno",
        }
    }

    fn executable(self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp",
            Self::Ffmpeg => "ffmpeg",
            Self::Deno => "deno",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::YtDlp => "yt-dlp",
            Self::Ffmpeg => "FFmpeg",
            Self::Deno => "Deno",
        }
    }
}

async fn verify_engine_binary(engine: InstallableEngine, binary: &Path) -> Result<(), String> {
    let version_argument = match engine {
        InstallableEngine::YtDlp | InstallableEngine::Deno => "--version",
        InstallableEngine::Ffmpeg => "-version",
    };
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        Command::new(binary)
            .arg(version_argument)
            .creation_flags(0x0800_0000)
            .output(),
    )
    .await
    .map_err(|_| "version check timed out".to_string())?
    .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        let details = short_output(&format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        Err(if details.is_empty() {
            format!("process exited with {}", output.status)
        } else {
            details
        })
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
                match find_tool_binary(engine.executable()) {
                    Some(binary) => match verify_engine_binary(engine, &binary).await {
                        Ok(()) => Ok(()),
                        Err(error) => Err(format!(
                            "{} was found but failed its version check: {error}",
                            engine.label()
                        )),
                    },
                    None => Err(format!(
                        "{} was installed, but its executable could not be located. Restart alt2 and check again.",
                        engine.label()
                    )),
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
            crate::diagnostic_log!("{error}");
        }

        let ytdlp_installed = find_tool_binary("yt-dlp").is_some();
        let ffmpeg_installed = find_tool_binary("ffmpeg").is_some();
        let js_runtime_installed =
            find_tool_binary("deno").is_some() || find_tool_binary_on_path("node").is_some();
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

pub(super) fn short_output(output: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::{
        find_named_executable, find_tool_binary_in, find_tool_binary_on_path_in,
        supported_updates_from_winget_listing, verify_engine_binary, InstallableEngine,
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
    fn winget_update_check_only_selects_supported_package_ids() {
        let listing = "Name Id Version Available Source\nFFmpeg Gyan.FFmpeg.Essentials 7.1 7.2 winget\nNode OpenJS.NodeJS.LTS 22.0 22.1 winget\nUnrelated Example.Other 1.0 2.0 winget";
        assert_eq!(
            supported_updates_from_winget_listing(listing),
            vec!["Gyan.FFmpeg.Essentials", "OpenJS.NodeJS.LTS"]
        );
        assert!(supported_updates_from_winget_listing("No applicable upgrade found").is_empty());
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

    #[tokio::test]
    async fn install_verification_rejects_a_pe_named_binary_that_cannot_run() {
        let root = temp_root();
        let binary = root.join("deno.exe");
        write_pe(&binary);
        let result = verify_engine_binary(InstallableEngine::Deno, &binary).await;
        assert!(result.is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
