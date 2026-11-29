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
            eprintln!("Güncelleme sonucu arayüze aktarılamadı: {error}");
        }
    });
}

#[derive(Clone, Copy)]
pub(super) enum InstallableEngine {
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
                if find_tool_binary(engine.executable()).is_some() {
                    Ok(())
                } else {
                    Err(format!(
                        "{} was installed, but its executable could not be located. Restart alt2 and check again.",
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

pub(super) fn resolve_ytdlp(base: &YtDlp) -> YtDlp {
    let mut resolved = base.clone();
    if let Some(path) = find_tool_binary("yt-dlp") {
        resolved.bin = path;
    }
    resolved.ffmpeg = find_tool_binary("ffmpeg");
    resolved
}

pub(super) fn find_tool_binary(name: &str) -> Option<PathBuf> {
    let executable = format!("{name}.exe");
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let mut search_directories = Vec::new();

    if let Some(local_app_data) = &local_app_data {
        search_directories.push(local_app_data.join("alt2").join("bin"));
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

pub(super) fn find_named_executable(
    root: &Path,
    executable: &str,
    depth: usize,
) -> Option<PathBuf> {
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
