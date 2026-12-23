use crate::cleanup::run_disk_cleanup;
use crate::pipeline::PipelineRuntime;
use comic_core::resource::{SystemSnapshot, check_job_disk_budget};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{error, info, warn};

/// Spawn the single-concurrency background job queue worker + idle ONNX model unloader
/// + scheduled disk housekeeping.
/// Replaces both `queue_worker.py` and `xianscan_sidecar.py` idle memory waste.
pub fn spawn_background_worker(runtime: Arc<PipelineRuntime>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if let Ok(recovered) = runtime.db.recover_stale_processing_jobs(0.0) {
            if recovered > 0 {
                warn!(recovered, "Recovered interrupted PROCESSING jobs back to QUEUED on startup");
            }
        }
        info!("Background queue worker started (single-binary Rust mode)");

        let mut next_cleanup_at = Instant::now() + Duration::from_secs(60);

        loop {
            runtime.unload_idle_models();

            if Instant::now() >= next_cleanup_at {
                next_cleanup_at = Instant::now() + Duration::from_secs(6 * 3600);
                let enabled = runtime
                    .db
                    .get_setting("auto_cleanup_enabled", "true")
                    .unwrap_or_else(|_| "true".into());
                if enabled != "false" {
                    let days = runtime
                        .db
                        .get_setting("auto_cleanup_days", "7")
                        .ok()
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(7)
                        .clamp(1, 365);
                    match run_disk_cleanup(&runtime.db, &runtime.cfg.jobs_dir, days, 5, false) {
                        Ok(rep) if rep.files_removed > 0 => {
                            info!(
                                removed = rep.files_removed,
                                freed_mb = (rep.bytes_freed as f64 / (1024.0 * 1024.0)),
                                retention_days = days,
                                "Scheduled disk auto-cleanup completed"
                            );
                        }
                        Ok(_) => {}
                        Err(err) => warn!(error = %err, "Scheduled disk auto-cleanup failed"),
                    }
                }
            }

            let poll_secs = runtime
                .db
                .get_setting("poll_interval_seconds", "3")
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(runtime.cfg.poll_interval_secs)
                .clamp(1, 30);

            let min_ram_mb = runtime
                .db
                .get_setting(
                    "minimum_free_ram_mb",
                    &runtime.cfg.min_free_ram_mb.to_string(),
                )
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(runtime.cfg.min_free_ram_mb);

            let snap = SystemSnapshot::capture();
            if snap.available_ram_mb() < min_ram_mb {
                warn!(
                    avail_mb = snap.available_ram_mb(),
                    min_ram_mb,
                    "Low available RAM; deferring job claim"
                );
                tokio::time::sleep(Duration::from_secs(poll_secs)).await;
                continue;
            }
            if snap.load_avg[0] > runtime.cfg.pause_load_1m {
                warn!(
                    load_1m = snap.load_avg[0],
                    threshold = runtime.cfg.pause_load_1m,
                    "High 1m CPU load; deferring job claim"
                );
                tokio::time::sleep(Duration::from_secs(poll_secs)).await;
                continue;
            }

            let claimed = match runtime.db.claim_next_job() {
                Ok(job) => job,
                Err(err) => {
                    error!(error = %err, "Failed to poll/claim next job");
                    tokio::time::sleep(Duration::from_secs(poll_secs)).await;
                    continue;
                }
            };

            let Some(job) = claimed else {
                tokio::time::sleep(Duration::from_secs(poll_secs)).await;
                continue;
            };

            // Disk budget admission check before doing heavy work
            let in_path = Path::new(&job.input_path);
            let out_path = Path::new(&job.output_path);
            let disk = check_job_disk_budget(&[in_path], out_path, runtime.cfg.min_free_disk_mb);
            if !disk.ok {
                let msg = format!(
                    "WAITING_DISK: available {} MB < needed {} MB",
                    disk.available_bytes / (1024 * 1024),
                    disk.needed_bytes / (1024 * 1024)
                );
                warn!(job_id = %job.id, %msg, "Deferring job due to low disk space");
                let _ = runtime
                    .db
                    .mark_job_waiting_resource(&job.id, "WAITING_DISK", &msg);
                tokio::time::sleep(Duration::from_secs(poll_secs * 2)).await;
                continue;
            }

            info!(job_id = %job.id, input = %job.input_path, "Claimed job");
            if let Err(err) = runtime.execute_job(&job).await {
                let err_str = format!("{err:#}");
                error!(job_id = %job.id, error = %err_str, "Job execution failed");
                let _ = runtime
                    .db
                    .finish_job(&job.id, "FAILED", "FAILED", job.progress, 0, Some(&err_str));
            }
        }
    })
}
