use alt2_core::{DownloadCommand, DownloadControl, QualityOption};
use std::time::{Duration, Instant};

pub const MAX_HUD_VISIBLE_BARS: usize = 4;
pub const HUD_ROW_HEIGHT_PX: f32 = 34.0;
pub const HUD_ROW_SPACING_PX: f32 = 6.0;
pub const HUD_OVERFLOW_PILL_HEIGHT_PX: f32 = 28.0;
pub const HUD_PADDING_PX: f32 = 8.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobStatus {
    Queued,
    Downloading,
    Converting,
    Failed {
        summary: String,
        expires_at: Instant,
    },
}

#[derive(Debug, Clone)]
pub struct ActiveJob {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub option: QualityOption,
    pub is_direct_file: bool,
    pub is_gif: bool,
    pub source_fps: Option<f64>,
    pub duration_secs: Option<f64>,
    pub download_progress: f32,
    pub convert_progress: f32,
    pub status: JobStatus,
    pub control: Option<DownloadControl>,
}

#[derive(Debug, Clone)]
pub struct HudJobView {
    pub id: u64,
    pub title: String,
    pub progress_text: String,
    pub download_progress: f32,
    pub convert_progress: f32,
    pub is_queued: bool,
    pub is_failed: bool,
    pub error_summary: String,
}

#[derive(Debug, Clone, Default)]
pub struct HudSnapshot {
    pub visible_jobs: Vec<HudJobView>,
    pub overflow_count: usize,
    pub height_px: f32,
}

#[derive(Default)]
pub struct DownloadManager {
    pub jobs: Vec<ActiveJob>,
    pub next_id: u64,
}

impl DownloadManager {
    pub fn new(starting_id: u64) -> Self {
        Self {
            jobs: Vec::new(),
            next_id: starting_id.max(1),
        }
    }

    pub fn allocate_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    #[allow(clippy::too_many_arguments)]
    pub fn enqueue(
        &mut self,
        id: u64,
        url: String,
        title: String,
        option: QualityOption,
        is_direct_file: bool,
        is_gif: bool,
        source_fps: Option<f64>,
        duration_secs: Option<f64>,
    ) {
        self.jobs.push(ActiveJob {
            id,
            url,
            title,
            option,
            is_direct_file,
            is_gif,
            source_fps,
            duration_secs,
            download_progress: 0.0,
            convert_progress: 0.0,
            status: JobStatus::Queued,
            control: None,
        });
    }

    pub fn running_count(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| matches!(j.status, JobStatus::Downloading | JobStatus::Converting))
            .count()
    }

    /// Promotes `Queued` jobs to `Downloading` up to `max_concurrent` (or all if `None`)
    /// and returns `(job_id, watch::Receiver<DownloadCommand>)` pairs ready to spawn.
    pub fn start_queued_jobs(
        &mut self,
        max_concurrent: Option<usize>,
    ) -> Vec<(ActiveJob, tokio::sync::watch::Receiver<DownloadCommand>)> {
        let mut running = self.running_count();
        let limit = max_concurrent.unwrap_or(usize::MAX);
        let mut started = Vec::new();

        for job in &mut self.jobs {
            if running >= limit {
                break;
            }
            if job.status == JobStatus::Queued {
                let (control, receiver) = DownloadControl::new();
                job.status = JobStatus::Downloading;
                job.control = Some(control);
                running += 1;
                started.push((job.clone(), receiver));
            }
        }
        started
    }

    pub fn update_progress(&mut self, id: u64, dl: f32, conv: f32) -> Option<JobStatus> {
        let job = self.jobs.iter_mut().find(|j| j.id == id)?;
        job.download_progress = dl.clamp(0.0, 1.0);
        job.convert_progress = conv.clamp(0.0, 1.0);
        if matches!(job.status, JobStatus::Downloading | JobStatus::Converting) {
            if job.convert_progress > 0.001 {
                job.status = JobStatus::Converting;
            } else {
                job.status = JobStatus::Downloading;
            }
        }
        Some(job.status.clone())
    }

    pub fn mark_completed(&mut self, id: u64) {
        self.jobs.retain(|j| j.id != id);
    }

    pub fn mark_failed(&mut self, id: u64, summary: String, display_for: Duration) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            job.control = None;
            job.status = JobStatus::Failed {
                summary,
                expires_at: Instant::now() + display_for,
            };
        }
    }

    pub fn prune_expired_failures(&mut self, now: Instant) -> bool {
        let before = self.jobs.len();
        self.jobs.retain(|j| match &j.status {
            JobStatus::Failed { expires_at, .. } => *expires_at > now,
            _ => true,
        });
        self.jobs.len() != before
    }

    pub fn has_failed_entries(&self) -> bool {
        self.jobs
            .iter()
            .any(|j| matches!(j.status, JobStatus::Failed { .. }))
    }

    pub fn cancel(&mut self, id: u64) -> bool {
        if let Some(pos) = self.jobs.iter().position(|j| j.id == id) {
            if let Some(control) = self.jobs[pos].control.take() {
                control.command(DownloadCommand::Cancelled);
            }
            self.jobs.remove(pos);
            true
        } else {
            false
        }
    }

    pub fn cancel_all(&mut self) {
        for job in &mut self.jobs {
            if let Some(control) = job.control.take() {
                control.command(DownloadCommand::Cancelled);
            }
        }
        self.jobs.clear();
    }

    pub fn progress_for(&self, id: u64) -> Option<(f32, f32)> {
        self.jobs
            .iter()
            .find(|j| j.id == id)
            .map(|j| (j.download_progress, j.convert_progress))
    }

    /// Computes the compact HUD snapshot: up to 4 visible bars + `+N` overflow count
    /// and exact logical window height.
    pub fn hud_snapshot(&self) -> HudSnapshot {
        if self.jobs.is_empty() {
            return HudSnapshot::default();
        }

        let visible_count = self.jobs.len().min(MAX_HUD_VISIBLE_BARS);
        let overflow_count = self.jobs.len().saturating_sub(MAX_HUD_VISIBLE_BARS);

        let visible_jobs = self
            .jobs
            .iter()
            .take(visible_count)
            .map(|job| {
                let (progress_text, is_queued, is_failed, error_summary) = match &job.status {
                    JobStatus::Queued => ("Queued".to_string(), true, false, String::new()),
                    JobStatus::Downloading => (
                        format!("{}%", (job.download_progress * 100.0).round() as u32),
                        false,
                        false,
                        String::new(),
                    ),
                    JobStatus::Converting => (
                        format!("{}%", (job.convert_progress * 100.0).round() as u32),
                        false,
                        false,
                        String::new(),
                    ),
                    JobStatus::Failed { summary, .. } => {
                        ("Failed".to_string(), false, true, summary.clone())
                    }
                };
                HudJobView {
                    id: job.id,
                    title: job.title.clone(),
                    progress_text,
                    download_progress: job.download_progress,
                    convert_progress: job.convert_progress,
                    is_queued,
                    is_failed,
                    error_summary,
                }
            })
            .collect();

        let rows_h = visible_count as f32 * HUD_ROW_HEIGHT_PX
            + visible_count.saturating_sub(1) as f32 * HUD_ROW_SPACING_PX;
        let overflow_h = if overflow_count > 0 {
            HUD_ROW_SPACING_PX + HUD_OVERFLOW_PILL_HEIGHT_PX
        } else {
            0.0
        };
        let height_px = HUD_PADDING_PX * 2.0 + rows_h + overflow_h;

        HudSnapshot {
            visible_jobs,
            overflow_count,
            height_px,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_option() -> QualityOption {
        QualityOption {
            label: "1080p".into(),
            args: Vec::new(),
        }
    }

    #[test]
    fn enforces_max_concurrency_and_queues_overflow() {
        let mut mgr = DownloadManager::new(1);
        for i in 1..=6 {
            let id = mgr.allocate_id();
            mgr.enqueue(
                id,
                format!("https://example.com/{i}"),
                format!("Video {i}"),
                dummy_option(),
                false,
                false,
                None,
                Some(60.0),
            );
        }

        let started = mgr.start_queued_jobs(Some(2));
        assert_eq!(started.len(), 2);
        assert_eq!(mgr.running_count(), 2);

        // HUD shows max 4 bars + "+2" overflow badge
        let snap = mgr.hud_snapshot();
        assert_eq!(snap.visible_jobs.len(), 4);
        assert_eq!(snap.overflow_count, 2);
        assert!(snap.height_px > 0.0);

        // Completing one job frees a slot for the next queued job
        mgr.mark_completed(started[0].0.id);
        let next = mgr.start_queued_jobs(Some(2));
        assert_eq!(next.len(), 1);
        assert_eq!(mgr.running_count(), 2);
        assert_eq!(mgr.hud_snapshot().overflow_count, 1);
    }

    #[test]
    fn failed_jobs_stay_visible_briefly_then_prune() {
        let mut mgr = DownloadManager::new(10);
        let id = mgr.allocate_id();
        mgr.enqueue(
            id,
            "https://example.com/x".into(),
            "Broken".into(),
            dummy_option(),
            false,
            false,
            None,
            None,
        );
        mgr.mark_failed(id, "Network timeout".into(), Duration::from_secs(3));
        assert!(mgr.has_failed_entries());
        let snap = mgr.hud_snapshot();
        assert_eq!(snap.visible_jobs.len(), 1);
        assert!(snap.visible_jobs[0].is_failed);
        assert_eq!(snap.visible_jobs[0].error_summary, "Network timeout");

        assert!(!mgr.prune_expired_failures(Instant::now()));
        assert!(mgr.prune_expired_failures(Instant::now() + Duration::from_secs(4)));
        assert!(mgr.hud_snapshot().visible_jobs.is_empty());
    }

    #[test]
    fn cancelling_queued_and_active_jobs_promotes_next_in_queue() {
        let mut mgr = DownloadManager::new(1);
        for i in 1..=3 {
            let id = mgr.allocate_id();
            mgr.enqueue(
                id,
                format!("https://example.com/{i}"),
                format!("Video {i}"),
                dummy_option(),
                false,
                false,
                None,
                None,
            );
        }

        // Start 1 active job; jobs 2 and 3 remain queued
        let started = mgr.start_queued_jobs(Some(1));
        assert_eq!(started.len(), 1);
        let active_id = started[0].0.id;
        let mut active_rx = started[0].1.clone();

        // Cancel queued job #2 directly
        assert!(mgr.cancel(2));
        assert_eq!(mgr.jobs.len(), 2);

        // Cancel active job #1 -> signals CancellationToken and promotes job #3
        assert!(mgr.cancel(active_id));
        assert_eq!(*active_rx.borrow_and_update(), DownloadCommand::Cancelled);
        let promoted = mgr.start_queued_jobs(Some(1));
        assert_eq!(promoted.len(), 1);
        assert_eq!(promoted[0].0.id, 3);
    }
}
