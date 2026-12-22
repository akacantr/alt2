pub mod classify;
pub mod control;
pub mod direct;
pub mod ytdlp;

pub use classify::{classify, LinkKind, SpotifyKind};
pub use control::{wait_until_running, DownloadCommand, DownloadControl};
pub use direct::{
    cleanup_direct_download, download_direct, download_direct_controlled,
    download_direct_controlled_limited, probe_direct, suggested_filename, DirectDownloadError,
    DirectFileInfo,
};
pub use ytdlp::{
    build_gif_ffmpeg_args, cleanup_ytdlp_job, convert_to_gif, parse_extra_args_str,
    quality_options, DownloadJob, DownloadOptions, MediaInfo, PlaylistEntry, Progress,
    QualityOption, YtDlp, YtDlpError,
};
