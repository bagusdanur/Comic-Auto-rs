use anyhow::Result;
use comic_core::{Database, now_unix_f64, resource::free_disk_bytes};
use serde::Serialize;
use std::path::{Path, PathBuf};

const MERGED_EXPORT_MAX_AGE_SECS: f64 = 3600.0;

#[derive(Debug, Clone, Serialize)]
pub struct DiskUsageSummary {
    pub jobs_bytes: u64,
    pub reclaimable_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskCleanupReport {
    pub jobs_scanned: usize,
    pub files_removed: usize,
    pub bytes_freed: u64,
    pub jobs_dir_bytes_before: u64,
    pub jobs_dir_bytes_after: u64,
    pub disk_available_bytes: u64,
}

#[derive(Debug)]
struct FinishedJobEntry {
    job_root: PathBuf,
    finished_at: f64,
}

fn load_finished_jobs(db: &Database) -> Vec<FinishedJobEntry> {
    let Ok(conn) = db.open() else {
        return Vec::new();
    };
    let Ok(mut stmt) = conn.prepare(
        "SELECT input_path, COALESCE(completed_at, updated_at) AS finished_at
         FROM jobs
         WHERE status NOT IN ('PROCESSING', 'QUEUED', 'WAITING_RESOURCE')
         ORDER BY finished_at DESC",
    ) else {
        return Vec::new();
    };
    stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))
        .map(|iter| {
            iter.filter_map(|res| res.ok())
                .filter_map(|(input_path, finished_at)| {
                    let root = Path::new(&input_path).parent()?.parent()?.to_path_buf();
                    Some(FinishedJobEntry {
                        job_root: root,
                        finished_at,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn collect_cleanup_candidates(
    db: &Database,
    jobs_dir: &Path,
    retention_days: u64,
    keep_recent_jobs: usize,
    prune_all_cleaned: bool,
) -> (usize, Vec<(PathBuf, u64)>) {
    let now = now_unix_f64();
    let retention_secs = (retention_days as f64) * 86_400.0;
    let jobs = load_finished_jobs(db);
    let jobs_scanned = jobs.len();
    let mut candidates: Vec<(PathBuf, u64)> = Vec::new();

    for (idx, job) in jobs.iter().enumerate() {
        if !job.job_root.starts_with(jobs_dir) || !job.job_root.is_dir() {
            continue;
        }
        let age_secs = (now - job.finished_at).max(0.0);
        let prune_cleaned =
            prune_all_cleaned || (age_secs > retention_secs && idx >= keep_recent_jobs);

        // 1. Metadata per-page intermediates
        let meta_dir = job.job_root.join("metadata");
        if let Ok(entries) = std::fs::read_dir(&meta_dir) {
            for entry in entries.flatten() {
                let pdir = entry.path();
                if !pdir.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.starts_with("page-") {
                    continue;
                }
                // Always reclaim redundant debug/duplicate PNGs (never read anywhere)
                for redundant in ["typeset.png", "mask-debug.png"] {
                    let f = pdir.join(redundant);
                    if f.is_file() {
                        let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
                        candidates.push((f, sz));
                    }
                }
                // Reclaim `cleaned.png` once outside retention window or on explicit prune
                if prune_cleaned {
                    let cleaned = pdir.join("cleaned.png");
                    if cleaned.is_file() {
                        let sz = cleaned.metadata().map(|m| m.len()).unwrap_or(0);
                        candidates.push((cleaned, sz));
                    }
                }
            }
        }

        // 2. Preview JPEGs and per-page download caches for aged/pruned jobs
        if prune_cleaned {
            let previews_dir = job.job_root.join("output").join("previews");
            if let Ok(entries) = std::fs::read_dir(&previews_dir) {
                for entry in entries.flatten() {
                    let f = entry.path();
                    if f.is_file()
                        && f.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("jpg"))
                    {
                        let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
                        candidates.push((f, sz));
                    }
                }
            }
            let downloads_dir = job.job_root.join("output").join("downloads");
            if let Ok(entries) = std::fs::read_dir(&downloads_dir) {
                for entry in entries.flatten() {
                    let f = entry.path();
                    if f.is_file() {
                        let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
                        candidates.push((f, sz));
                    }
                }
            }
        }
    }

    // 3. Stale temp ZIP exports under `jobs_dir/merged-exports/` (> 1 hour old)
    let merged_dir = jobs_dir.join("merged-exports");
    if let Ok(entries) = std::fs::read_dir(&merged_dir) {
        for entry in entries.flatten() {
            let f = entry.path();
            if !f.is_file() {
                continue;
            }
            if let Ok(meta) = f.metadata() {
                let age_ok = meta
                    .modified()
                    .ok()
                    .and_then(|m| m.elapsed().ok())
                    .is_some_and(|d| d.as_secs_f64() > MERGED_EXPORT_MAX_AGE_SECS);
                if age_ok {
                    candidates.push((f, meta.len()));
                }
            }
        }
    }

    (jobs_scanned, candidates)
}

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total += dir_size_bytes(&p);
        } else if let Ok(meta) = entry.metadata() {
            total += meta.len();
        }
    }
    total
}

/// Fast non-destructive estimate of `jobs_dir` size, reclaimable intermediates, and free disk space.
pub fn estimate_disk_usage(
    db: &Database,
    jobs_dir: &Path,
    retention_days: u64,
    keep_recent_jobs: usize,
) -> DiskUsageSummary {
    let jobs_bytes = dir_size_bytes(jobs_dir);
    let (_, candidates) = collect_cleanup_candidates(db, jobs_dir, retention_days, keep_recent_jobs, false);
    let reclaimable_bytes = candidates.iter().map(|(_, sz)| *sz).sum();
    let available_bytes = free_disk_bytes(jobs_dir);
    DiskUsageSummary {
        jobs_bytes,
        reclaimable_bytes,
        available_bytes,
    }
}

/// Safely prune redundant intermediate PNGs and aged cache files without ever touching
/// final rendered pages (`output/*.png`), deliverables (`chapter-translated.zip`), `original/*`,
/// or any metadata JSON files.
pub fn run_disk_cleanup(
    db: &Database,
    jobs_dir: &Path,
    retention_days: u64,
    keep_recent_jobs: usize,
    prune_all_cleaned: bool,
) -> Result<DiskCleanupReport> {
    let before = dir_size_bytes(jobs_dir);
    let (jobs_scanned, candidates) =
        collect_cleanup_candidates(db, jobs_dir, retention_days, keep_recent_jobs, prune_all_cleaned);

    let mut files_removed = 0usize;
    let mut bytes_freed = 0u64;
    for (path, size) in candidates {
        if std::fs::remove_file(&path).is_ok() {
            files_removed += 1;
            bytes_freed = bytes_freed.saturating_add(size);
        }
    }

    let after = dir_size_bytes(jobs_dir);
    let available = free_disk_bytes(jobs_dir);
    Ok(DiskCleanupReport {
        jobs_scanned,
        files_removed,
        bytes_freed,
        jobs_dir_bytes_before: before,
        jobs_dir_bytes_after: after,
        disk_available_bytes: available,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cleanup_prunes_intermediates_and_preserves_deliverables() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::new(tmp.path().join("test.sqlite3"));
        db.init().unwrap();
        let jobs_dir = tmp.path().join("jobs");

        // Create an old finished job (10 days old)
        let job_root = jobs_dir.join("library/test-comic/chapter-1/old-job");
        let orig_dir = job_root.join("original");
        let out_dir = job_root.join("output");
        let prev_dir = out_dir.join("previews");
        let dl_dir = out_dir.join("downloads");
        let pmeta = job_root.join("metadata/page-001");
        std::fs::create_dir_all(&orig_dir).unwrap();
        std::fs::create_dir_all(&prev_dir).unwrap();
        std::fs::create_dir_all(&dl_dir).unwrap();
        std::fs::create_dir_all(&pmeta).unwrap();

        let inp = orig_dir.join("001.png");
        let out_png = out_dir.join("001.png");
        let out_zip = out_dir.join("chapter-translated.zip");
        std::fs::write(&inp, vec![1u8; 64]).unwrap();
        std::fs::write(&out_png, vec![2u8; 128]).unwrap();
        std::fs::write(&out_zip, vec![3u8; 256]).unwrap();
        std::fs::write(pmeta.join("ocr-result.json"), "{}").unwrap();
        std::fs::write(pmeta.join("typeset.png"), vec![4u8; 512]).unwrap();
        std::fs::write(pmeta.join("mask-debug.png"), vec![5u8; 512]).unwrap();
        std::fs::write(pmeta.join("cleaned.png"), vec![6u8; 512]).unwrap();
        std::fs::write(prev_dir.join("img@960.jpg"), vec![7u8; 256]).unwrap();
        std::fs::write(dl_dir.join("001.webp"), vec![8u8; 128]).unwrap();

        let job = db
            .enqueue_job(&inp, &out_zip, Some(&out_zip), &json!({"title":"Test"}))
            .unwrap();
        db.finish_job(&job.id, "COMPLETED", "DONE", 1.0, 0, None)
            .unwrap();
        // Backdate completed_at by 10 days
        let conn = db.open().unwrap();
        let ten_days_ago = now_unix_f64() - 10.0 * 86_400.0;
        conn.execute(
            "UPDATE jobs SET completed_at=?, updated_at=? WHERE id=?",
            rusqlite::params![ten_days_ago, ten_days_ago, job.id],
        )
        .unwrap();

        let report = run_disk_cleanup(&db, &jobs_dir, 7, 0, false).unwrap();
        assert_eq!(report.jobs_scanned, 1);
        assert_eq!(report.files_removed, 5);
        assert!(report.bytes_freed >= 512 * 3 + 256 + 128);

        // Intermediates & caches must be gone
        assert!(!pmeta.join("typeset.png").exists());
        assert!(!pmeta.join("mask-debug.png").exists());
        assert!(!pmeta.join("cleaned.png").exists());
        assert!(!prev_dir.join("img@960.jpg").exists());
        assert!(!dl_dir.join("001.webp").exists());

        // Deliverables, originals, and JSON metadata MUST remain untouched
        assert!(inp.exists());
        assert!(out_png.exists());
        assert!(out_zip.exists());
        assert!(pmeta.join("ocr-result.json").exists());
    }
}
