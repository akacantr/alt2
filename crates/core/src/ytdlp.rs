use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum YtDlpError {
    #[error("yt-dlp çalıştırılamadı (kurulu ve PATH'te mi?): {0}")]
    Io(#[from] std::io::Error),
    #[error("yt-dlp hata verdi: {0}")]
    Failed(String),
    #[error("yt-dlp çıktısı çözümlenemedi: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("yt-dlp tamamlandı ancak çıktı dosyasının yolu alınamadı")]
    MissingOutputPath,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Format {
    pub format_id: Option<String>,
    pub ext: Option<String>,
    pub height: Option<u32>,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MediaInfo {
    pub id: Option<String>,
    pub title: Option<String>,
    pub uploader: Option<String>,
    pub duration: Option<f64>,
    #[serde(default)]
    pub thumbnail: Option<String>,
    #[serde(rename = "_type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub formats: Vec<Format>,
    #[serde(default)]
    pub entries: Vec<serde_json::Value>,
}

impl MediaInfo {
    pub fn is_playlist(&self) -> bool {
        self.kind.as_deref() == Some("playlist")
    }
}

#[derive(Debug, Clone)]
pub struct QualityOption {
    pub label: String,
    pub args: Vec<String>,
}

impl QualityOption {
    fn new(label: impl Into<String>, args: &[&str]) -> Self {
        Self {
            label: label.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
        }
    }
}

pub fn quality_options(info: &MediaInfo) -> Vec<QualityOption> {
    let mut opts = vec![QualityOption::new(
        "En iyi kalite (otomatik)",
        &["-f", "bv*+ba/b", "--merge-output-format", "mp4"],
    )];

    let mut heights: Vec<u32> = info
        .formats
        .iter()
        .filter(|f| f.vcodec.as_deref().is_some_and(|v| v != "none"))
        .filter_map(|f| f.height)
        .collect();
    heights.sort_unstable_by(|a, b| b.cmp(a));
    heights.dedup();

    for h in heights {
        let selector = format!("bv*[height<={h}]+ba/b[height<={h}]");
        opts.push(QualityOption {
            label: format!("{h}p (mp4)"),
            args: vec![
                "-f".into(),
                selector,
                "--merge-output-format".into(),
                "mp4".into(),
            ],
        });
    }

    opts.push(QualityOption::new(
        "Sadece ses (MP3)",
        &["-x", "--audio-format", "mp3", "--audio-quality", "0"],
    ));
    opts
}

#[derive(Debug, Clone)]
pub struct Progress {
    pub percent: f32,
    pub speed: String,
    pub eta: String,
}

impl Progress {
    fn parse(line: &str) -> Option<Self> {
        let rest = line.strip_prefix("ALT2|")?;
        let mut it = rest.split('|');
        let percent = it
            .next()?
            .trim()
            .trim_end_matches('%')
            .trim()
            .parse::<f32>()
            .ok()?;
        if !percent.is_finite() {
            return None;
        }
        let speed = it.next()?.trim().to_string();
        let eta = it.next()?.trim().to_string();
        Some(Self {
            percent,
            speed,
            eta,
        })
    }
}

fn parse_output_path(line: &str) -> Option<PathBuf> {
    line.strip_prefix("ALT2FILE|")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

#[derive(Debug, Clone)]
pub struct YtDlp {
    pub bin: PathBuf,
    pub ffmpeg: Option<PathBuf>,
    pub extra_args: Vec<String>,
}

impl Default for YtDlp {
    fn default() -> Self {
        Self {
            bin: PathBuf::from("yt-dlp"),
            ffmpeg: None,
            extra_args: Vec::new(),
        }
    }
}

impl YtDlp {
    pub fn new(bin: impl Into<PathBuf>) -> Self {
        Self {
            bin: bin.into(),
            ffmpeg: None,
            extra_args: Vec::new(),
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.stdin(Stdio::null()).kill_on_drop(true);
        if let Some(ff) = &self.ffmpeg {
            cmd.arg("--ffmpeg-location").arg(ff);
        }
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        cmd
    }

    pub async fn probe(&self, url: &str) -> Result<MediaInfo, YtDlpError> {
        let out = self
            .command()
            .args(["-J", "--no-warnings", "--flat-playlist"])
            .args(&self.extra_args)
            .arg("--")
            .arg(url)
            .output()
            .await?;
        if !out.status.success() {
            return Err(YtDlpError::Failed(
                String::from_utf8_lossy(&out.stderr).trim().to_string(),
            ));
        }
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    pub async fn update(&self) -> Result<String, YtDlpError> {
        let out = self.command().arg("--update").output().await?;
        let output = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .trim()
        .to_string();
        if !out.status.success() {
            return Err(YtDlpError::Failed(if output.is_empty() {
                format!("yt-dlp güncellemesi başarısız oldu: {}", out.status)
            } else {
                output
            }));
        }
        Ok(output)
    }

    pub async fn download(
        &self,
        url: &str,
        out_dir: &Path,
        option: &QualityOption,
        mut on_progress: impl FnMut(Progress),
    ) -> Result<PathBuf, YtDlpError> {
        let mut child = self
            .command()
            .args([
                "--progress",
                "--newline",
                "--no-warnings",
                "--color",
                "never",
                "--no-playlist",
                "--windows-filenames",
                "--progress-template",
                "download:ALT2|%(progress._percent)s|%(progress._speed_str)s|%(progress._eta_str)s",
                "--print",
                "after_move:ALT2FILE|%(filepath)s",
                "-o",
                "%(title)s [%(id)s].%(ext)s",
                "-P",
            ])
            .arg(out_dir)
            .args(&option.args)
            .args(&self.extra_args)
            .arg("--")
            .arg(url)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stdout = child.stdout.take().expect("stdout piped");
        let mut stderr = child.stderr.take().expect("stderr piped");

        let err_task = tokio::spawn(async move {
            let mut s = String::new();
            let _ = stderr.read_to_string(&mut s).await;
            s
        });

        let mut lines = BufReader::new(stdout).lines();
        let mut output_path = None;
        while let Some(line) = lines.next_line().await? {
            if let Some(path) = parse_output_path(&line) {
                output_path = Some(path);
            } else if let Some(p) = Progress::parse(&line) {
                on_progress(p);
            }
        }

        let status = child.wait().await?;
        let stderr = err_task.await.unwrap_or_default();
        if !status.success() {
            return Err(YtDlpError::Failed(stderr.trim().to_string()));
        }
        output_path.ok_or(YtDlpError::MissingOutputPath)
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_output_path, MediaInfo, Progress};
    use std::path::PathBuf;

    #[test]
    fn parses_numeric_download_progress_template() {
        let progress = Progress::parse("ALT2|12.5|1.2MiB/s|00:03").unwrap();
        assert_eq!(progress.percent, 12.5);
        assert_eq!(progress.speed, "1.2MiB/s");
        assert_eq!(progress.eta, "00:03");
    }

    #[test]
    fn parses_yt_dlp_output_path() {
        let path = r"ALT2FILE|C:\Users\user\Downloads\video.mp4";
        assert_eq!(
            parse_output_path(path),
            Some(PathBuf::from(r"C:\Users\user\Downloads\video.mp4"))
        );
    }

    #[test]
    fn ignores_unrelated_and_empty_output_lines() {
        assert_eq!(parse_output_path("some yt-dlp output"), None);
        assert_eq!(parse_output_path("ALT2FILE|"), None);
    }

    #[test]
    fn reads_thumbnail_url_when_available_and_allows_it_to_be_missing() {
        let with_thumbnail: MediaInfo =
            serde_json::from_str(r#"{"thumbnail":"https://example.com/thumb.jpg"}"#).unwrap();
        let without_thumbnail: MediaInfo = serde_json::from_str("{}").unwrap();

        assert_eq!(
            with_thumbnail.thumbnail.as_deref(),
            Some("https://example.com/thumb.jpg")
        );
        assert_eq!(without_thumbnail.thumbnail, None);
    }

    #[test]
    fn identifies_playlist_metadata_from_flat_probe_results() {
        let playlist: MediaInfo =
            serde_json::from_str(r#"{"_type":"playlist","entries":[{"id":"one"},{"id":"two"}]}"#)
                .unwrap();
        let video: MediaInfo = serde_json::from_str(r#"{"_type":"video","id":"one"}"#).unwrap();

        assert!(playlist.is_playlist());
        assert_eq!(playlist.entries.len(), 2);
        assert!(!video.is_playlist());
    }
}
