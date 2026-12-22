#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedError {
    pub summary: String,
    pub detail: String,
}

/// Extracts the most relevant `ERROR:` line from `yt-dlp` / `ffmpeg` output and
/// maps frequent failure modes to clear, actionable user-facing summaries while
/// preserving the raw technical detail for inspection or copying.
pub fn parse_error(raw: &str) -> ParsedError {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedError {
            summary: "Unexpected download error".into(),
            detail: "No error details were reported.".into(),
        };
    }

    let primary_line = trimmed
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with("ERROR:"))
        .or_else(|| trimmed.lines().rev().find(|line| !line.trim().is_empty()))
        .unwrap_or(trimmed)
        .trim();

    let clean_primary = primary_line
        .strip_prefix("ERROR:")
        .map(str::trim)
        .unwrap_or(primary_line);

    let lower = trimmed.to_ascii_lowercase();
    let summary = if lower.contains("yt-dlp not found") {
        "yt-dlp not found (check Settings -> System)".to_string()
    } else if (lower.contains("ffmpeg") || lower.contains("ffprobe"))
        && (lower.contains("not found")
            || lower.contains("not installed")
            || lower.contains("no such file"))
    {
        "ffmpeg not found in PATH".to_string()
    } else if lower.contains("sign in to confirm")
        || lower.contains("cookies-from-browser")
        || lower.contains("confirm your age")
        || lower.contains("login required")
        || lower.contains("authentication")
        || lower.contains("http error 403")
        || lower.contains("http error 401")
    {
        "Sign-in / browser cookies required (check Settings -> Downloads)".to_string()
    } else if lower.contains("video unavailable")
        || lower.contains("private video")
        || lower.contains("this video is private")
        || lower.contains("been removed")
        || lower.contains("account associated with this video has been terminated")
        || lower.contains("http error 404")
    {
        "Video unavailable or private".to_string()
    } else if lower.contains("unsupported url")
        || lower.contains("invalid url")
        || lower.contains("invalid link")
        || lower.contains("is not a valid url")
    {
        "Invalid or unsupported URL".to_string()
    } else if lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("unable to download webpage")
        || lower.contains("connection")
        || lower.contains("getaddrinfo")
        || lower.contains("name or service not known")
        || lower.contains("network")
    {
        "Network timeout / connection failed".to_string()
    } else if lower.contains("requested format is not available") {
        "Selected quality or format is not available".to_string()
    } else if lower.contains("cancelled") {
        "Download cancelled".to_string()
    } else {
        truncate_chars(clean_primary, 92)
    };

    let detail = truncate_chars(clean_primary, 420);
    ParsedError { summary, detail }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let shortened: String = text.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{shortened}...")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_common_ytdlp_and_ffmpeg_errors_to_clear_summaries() {
        let auth = parse_error(
            "WARNING: something\nERROR: [youtube] abc123: Sign in to confirm you’re not a bot.",
        );
        assert_eq!(
            auth.summary,
            "Sign-in / browser cookies required (check Settings -> Downloads)"
        );
        assert!(auth.detail.contains("Sign in to confirm"));

        let private =
            parse_error("ERROR: [youtube] xyz: Private video. Sign in if you have access");
        assert_eq!(private.summary, "Video unavailable or private");

        let ffmpeg = parse_error("ERROR: Postprocessing: ffprobe and ffmpeg not found.");
        assert_eq!(ffmpeg.summary, "ffmpeg not found in PATH");

        let net = parse_error("ERROR: Unable to download webpage: <urlopen error timed out>");
        assert_eq!(net.summary, "Network timeout / connection failed");

        let bad_url = parse_error("ERROR: Unsupported URL: https://example.com/nope");
        assert_eq!(bad_url.summary, "Invalid or unsupported URL");
    }

    #[test]
    fn preserves_unknown_error_line_cleanly() {
        let other = parse_error("some info\nERROR: Disk quota exceeded on drive D:");
        assert_eq!(other.summary, "Disk quota exceeded on drive D:");
        assert_eq!(other.detail, "Disk quota exceeded on drive D:");
    }
}
