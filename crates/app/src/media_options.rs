use super::*;

pub(super) fn parse_advanced_args(text: &str) -> Result<Vec<String>, String> {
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
        "--limit-rate",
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

pub(super) fn configured_ytdlp(base: &YtDlp) -> Result<YtDlp, String> {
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
    append_speed_limit_args(&mut args, settings.speed_limit_kib);

    let mut configured = resolve_ytdlp(base);
    configured.extra_args = args;
    Ok(configured)
}

pub(super) fn append_speed_limit_args(args: &mut Vec<String>, speed_limit_kib: u32) {
    if speed_limit_kib > 0 {
        args.push("--limit-rate".into());
        args.push(format!("{speed_limit_kib}K"));
    }
}

pub(super) fn apply_preferred_format(option: &mut QualityOption, format: &str) {
    let mut changed = false;
    for flag in ["--merge-output-format", "--remux-video"] {
        if let Some(index) = option.args.iter().position(|argument| argument == flag) {
            if let Some(container) = option.args.get_mut(index + 1) {
                *container = format.to_ascii_lowercase();
                changed = true;
            }
        }
    }
    if !changed {
        return;
    }
    if option.label.contains("(otomatik)") {
        option.label = format!("En iyi kalite ({format})");
    } else if option.label.contains("(mp4)") {
        option.label = option.label.replace("(mp4)", &format!("({format})"));
    }
}

pub(super) fn apply_audio_preferences(option: &mut QualityOption, format: &str, quality: &str) {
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

pub(super) fn default_option_index(options: &[QualityOption], preference: &str) -> usize {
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

pub(super) fn selected_format(option: &QualityOption) -> String {
    option
        .args
        .windows(2)
        .find_map(|args| {
            matches!(args[0].as_str(), "--audio-format" | "--merge-output-format")
                .then(|| args[1].to_uppercase())
        })
        .unwrap_or_else(|| "Otomatik".to_string())
}

#[cfg(test)]
mod tests {
    use super::append_speed_limit_args;

    #[test]
    fn per_download_speed_limit_is_forwarded_to_every_ytdlp_child() {
        let mut unlimited = Vec::new();
        append_speed_limit_args(&mut unlimited, 0);
        assert!(unlimited.is_empty());

        let mut limited = Vec::new();
        append_speed_limit_args(&mut limited, 1024);
        assert_eq!(limited, ["--limit-rate", "1024K"]);
    }
}
