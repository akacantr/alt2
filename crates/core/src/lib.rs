pub mod classify;
pub mod direct;
pub mod ytdlp;

pub use classify::{classify, LinkKind, SpotifyKind};
pub use direct::{download_direct, suggested_filename, DirectDownloadError};
pub use ytdlp::{quality_options, MediaInfo, Progress, QualityOption, YtDlp, YtDlpError};
