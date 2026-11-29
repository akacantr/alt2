pub mod classify;
pub mod ytdlp;

pub use classify::{classify, LinkKind, SpotifyKind};
pub use ytdlp::{quality_options, MediaInfo, Progress, QualityOption, YtDlp, YtDlpError};
