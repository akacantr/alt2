use super::*;

pub(super) fn check_engine_updates(ui: &BarWindow, rt: &Handle, yt: &YtDlp) {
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
            crate::diagnostic_log!("Güncelleme sonucu arayüze aktarılamadı: {error}");
        }
    });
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
        verify_engine_binary, InstallableEngine,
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
