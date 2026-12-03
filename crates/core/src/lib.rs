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
    cleanup_ytdlp_job, quality_options, DownloadJob, MediaInfo, PlaylistEntry, Progress,
    QualityOption, YtDlp, YtDlpError,
};
