use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotifyKind {
    Track,
    Album,
    Playlist,
    Artist,
    Episode,
    Show,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkKind {
    Magnet,
    TorrentFile,
    Spotify(SpotifyKind),
    DirectFile,
    Media,
}

const DIRECT_EXTENSIONS: &[&str] = &[
    "zip", "rar", "7z", "tar", "gz", "xz", "iso", "exe", "msi", "dmg", "apk", "pdf", "epub",
    "docx", "xlsx", "pptx", "jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "mp4",
    "m4v", "mkv", "mov", "webm", "avi", "mpeg", "mpg", "ts", "mp3", "m4a", "aac", "ogg", "opus",
    "flac", "wav", "wma", "aiff", "srt", "vtt", "ass", "json", "csv", "txt", "xml", "bin",
];

pub fn classify(input: &str) -> Option<LinkKind> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }

    if input
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("magnet:"))
    {
        return Some(LinkKind::Magnet);
    }

    let url = parse_http_url(input)?;
    let host = url.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);

    if host == "open.spotify.com" {
        return Some(LinkKind::Spotify(spotify_kind(&url)));
    }

    let path = url.path().to_ascii_lowercase();
    if path.ends_with(".torrent") {
        return Some(LinkKind::TorrentFile);
    }

    if let Some(ext) = path.rsplit('.').next() {
        if !ext.contains('/') && DIRECT_EXTENSIONS.contains(&ext) {
            return Some(LinkKind::DirectFile);
        }
    }

    Some(LinkKind::Media)
}

fn parse_http_url(s: &str) -> Option<Url> {
    if s.chars().any(char::is_whitespace) {
        return None;
    }
    let candidate = if s.contains("://") {
        s.to_string()
    } else {
        format!("https://{s}")
    };
    let url = Url::parse(&candidate).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if !url.host_str()?.contains('.') {
        return None;
    }
    Some(url)
}

fn spotify_kind(url: &Url) -> SpotifyKind {
    let mut segs = url
        .path_segments()
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty() && !s.starts_with("intl-"));
    match segs.next() {
        Some("track") => SpotifyKind::Track,
        Some("album") => SpotifyKind::Album,
        Some("playlist") => SpotifyKind::Playlist,
        Some("artist") => SpotifyKind::Artist,
        Some("episode") => SpotifyKind::Episode,
        Some("show") => SpotifyKind::Show,
        _ => SpotifyKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnet() {
        assert_eq!(
            classify("magnet:?xt=urn:btih:abc123"),
            Some(LinkKind::Magnet)
        );
        assert_eq!(
            classify("  MAGNET:?xt=urn:btih:abc123 "),
            Some(LinkKind::Magnet)
        );
    }

    #[test]
    fn torrent_file() {
        assert_eq!(
            classify("https://example.com/files/ubuntu.torrent"),
            Some(LinkKind::TorrentFile)
        );
    }

    #[test]
    fn spotify() {
        assert_eq!(
            classify("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=abc"),
            Some(LinkKind::Spotify(SpotifyKind::Track))
        );
        assert_eq!(
            classify("https://open.spotify.com/intl-tr/album/1DFixLWuPkv3KT3TnV35m3"),
            Some(LinkKind::Spotify(SpotifyKind::Album))
        );
    }

    #[test]
    fn media_and_scheme_less() {
        assert_eq!(
            classify("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some(LinkKind::Media)
        );
        assert_eq!(classify("youtu.be/dQw4w9WgXcQ"), Some(LinkKind::Media));
    }

    #[test]
    fn direct_file() {
        assert_eq!(
            classify("https://example.com/dl/setup.EXE"),
            Some(LinkKind::DirectFile)
        );
        assert_eq!(
            classify("https://cdn.example.com/video.mp4?token=abc"),
            Some(LinkKind::DirectFile)
        );
        assert_eq!(
            classify("https://cdn.example.com/audio.m4a?download=1"),
            Some(LinkKind::DirectFile)
        );
        assert_eq!(
            classify("https://cdn.example.com/stream.m3u8"),
            Some(LinkKind::Media)
        );
    }

    #[test]
    fn not_a_link() {
        assert_eq!(classify(""), None);
        assert_eq!(classify("merhaba"), None);
        assert_eq!(classify("bu bir link degil"), None);
        assert_eq!(classify("ftp://example.com/a.zip"), None);
    }
}
