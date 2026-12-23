use crate::types::*;
use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Thread-safe handle factory to the production-compatible SQLite database (`translator.sqlite3`).
/// Uses WAL mode, foreign keys, and 30s busy_timeout matching `queue_db.py` & `api/src/server.ts`.
#[derive(Debug, Clone)]
pub struct Database {
    path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueMove {
    Up,
    Down,
    Top,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueOrderEntry {
    pub id: String,
    pub position: usize,
}

impl Database {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn open(&self) -> Result<Connection> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(&self.path)
            .with_context(|| format!("failed to open SQLite DB at {}", self.path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA foreign_keys=ON;
             PRAGMA busy_timeout=30000;
             PRAGMA synchronous=NORMAL;",
        )?;
        Ok(conn)
    }

    /// Initialize/migrate the exact production SQLite schema.
    pub fn init(&self) -> Result<()> {
        let conn = self.open()?;
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS comics (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                slug TEXT NOT NULL UNIQUE,
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL,
                category TEXT NOT NULL DEFAULT 'manhwa'
            );
            CREATE TABLE IF NOT EXISTS chapters (
                id TEXT PRIMARY KEY,
                comic_id TEXT NOT NULL REFERENCES comics(id) ON DELETE CASCADE,
                number TEXT NOT NULL,
                slug TEXT NOT NULL,
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL,
                UNIQUE(comic_id, slug)
            );
            CREATE TABLE IF NOT EXISTS glossaries (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL UNIQUE,
                entries_json TEXT NOT NULL DEFAULT '{}',
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL
            );
            CREATE TABLE IF NOT EXISTS jobs (
                id TEXT PRIMARY KEY,
                status TEXT NOT NULL,
                input_path TEXT NOT NULL,
                output_path TEXT NOT NULL,
                requested_output_path TEXT,
                options_json TEXT NOT NULL DEFAULT '{}',
                stage TEXT NOT NULL DEFAULT 'QUEUED',
                progress REAL NOT NULL DEFAULT 0,
                review_count INTEGER NOT NULL DEFAULT 0,
                error TEXT,
                queue_position REAL,
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL,
                started_at REAL,
                completed_at REAL,
                heartbeat_at REAL
            );
            CREATE TABLE IF NOT EXISTS images (
                id TEXT PRIMARY KEY,
                job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
                filename TEXT NOT NULL,
                width INTEGER,
                height INTEGER,
                status TEXT NOT NULL,
                output_path TEXT,
                metadata_path TEXT,
                region_count INTEGER NOT NULL DEFAULT 0,
                crop_top INTEGER NOT NULL DEFAULT 0,
                crop_bottom INTEGER NOT NULL DEFAULT 0,
                crop_updated_at REAL NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS regions (
                id TEXT PRIMARY KEY,
                image_id TEXT NOT NULL REFERENCES images(id) ON DELETE CASCADE,
                source_text TEXT,
                translation TEXT,
                bbox_json TEXT NOT NULL,
                status TEXT NOT NULL,
                metadata_json TEXT NOT NULL DEFAULT '{}'
            );
            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL,
                updated_at REAL NOT NULL
            );
            CREATE TABLE IF NOT EXISTS memory_jobs (
                id TEXT PRIMARY KEY,
                comic_id TEXT NOT NULL REFERENCES comics(id) ON DELETE CASCADE,
                chapter_number TEXT NOT NULL,
                status TEXT NOT NULL,
                stage TEXT NOT NULL DEFAULT 'QUEUED',
                progress REAL NOT NULL DEFAULT 0,
                raw_zip_path TEXT NOT NULL,
                translated_zip_path TEXT NOT NULL,
                work_path TEXT NOT NULL,
                proposal_json TEXT,
                error TEXT,
                created_at REAL NOT NULL,
                updated_at REAL NOT NULL,
                started_at REAL,
                completed_at REAL,
                heartbeat_at REAL
            );
            CREATE TABLE IF NOT EXISTS memory_references (
                id TEXT PRIMARY KEY,
                comic_id TEXT NOT NULL REFERENCES comics(id) ON DELETE CASCADE,
                memory_job_id TEXT REFERENCES memory_jobs(id) ON DELETE SET NULL,
                chapter_number TEXT NOT NULL,
                summary_json TEXT NOT NULL DEFAULT '{}',
                created_at REAL NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_chapters_comic ON chapters(comic_id, created_at);
            CREATE INDEX IF NOT EXISTS idx_jobs_queue_position ON jobs(status, queue_position, created_at);
            CREATE INDEX IF NOT EXISTS idx_jobs_status_created ON jobs(status, created_at);
            CREATE INDEX IF NOT EXISTS idx_memory_jobs_comic_created ON memory_jobs(comic_id, created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_memory_references_comic ON memory_references(comic_id, created_at DESC);
            CREATE UNIQUE INDEX IF NOT EXISTS idx_one_processing_job ON jobs((1)) WHERE status = 'PROCESSING';
            CREATE UNIQUE INDEX IF NOT EXISTS idx_one_processing_memory_job ON memory_jobs((1)) WHERE status = 'PROCESSING';
            "#,
        )?;

        // Backfill default settings if missing
        let now = now_unix_f64();
        for (k, v) in [
            ("concurrency", "1"),
            ("minimum_free_ram_mb", "768"),
            ("poll_interval_seconds", "3"),
        ] {
            conn.execute(
                "INSERT OR IGNORE INTO settings(key, value, updated_at) VALUES(?, ?, ?)",
                params![k, v, now],
            )?;
        }
        Ok(())
    }

    pub fn get_setting(&self, key: &str, default: &str) -> Result<String> {
        let conn = self.open()?;
        let val: Option<String> = conn
            .query_row("SELECT value FROM settings WHERE key=?", params![key], |r| r.get(0))
            .optional()?;
        Ok(val.unwrap_or_else(|| default.to_string()))
    }

    pub fn list_settings(&self) -> Result<Vec<SettingRow>> {
        let conn = self.open()?;
        let mut stmt = conn.prepare("SELECT key, value, updated_at FROM settings ORDER BY key")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SettingRow {
                    key: r.get(0)?,
                    value: r.get(1)?,
                    updated_at: r.get(2)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.open()?;
        conn.execute(
            "INSERT INTO settings(key, value, updated_at) VALUES(?, ?, ?)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at",
            params![key, value, now_unix_f64()],
        )?;
        Ok(())
    }

    pub fn enqueue_job(
        &self,
        input_path: &Path,
        output_path: &Path,
        requested_output_path: Option<&Path>,
        options: &Value,
    ) -> Result<JobRow> {
        let conn = self.open()?;
        let id = Uuid::new_v4().to_string();
        let now = now_unix_f64();
        let options_json = serde_json::to_string(options)?;
        conn.execute(
            "INSERT INTO jobs(id, status, input_path, output_path, requested_output_path, options_json, stage, progress, review_count, queue_position, created_at, updated_at)
             VALUES(?, 'QUEUED', ?, ?, ?, ?, 'QUEUED', 0, 0, ?, ?, ?)",
            params![
                id,
                input_path.to_string_lossy().as_ref(),
                output_path.to_string_lossy().as_ref(),
                requested_output_path.map(|p| p.to_string_lossy().to_string()),
                options_json,
                now,
                now,
                now,
            ],
        )?;
        self.get_job(&id)?.ok_or_else(|| anyhow!("failed to reload newly enqueued job"))
    }

    pub fn get_job(&self, job_id: &str) -> Result<Option<JobRow>> {
        let conn = self.open()?;
        conn.query_row(
            "SELECT id, status, input_path, output_path, requested_output_path, options_json,
                    stage, progress, review_count, error, queue_position,
                    created_at, updated_at, started_at, completed_at, heartbeat_at
             FROM jobs WHERE id=?",
            params![job_id],
            row_to_job,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_jobs(&self, limit: usize) -> Result<Vec<JobRow>> {
        let conn = self.open()?;
        let mut stmt = conn.prepare(
            "SELECT id, status, input_path, output_path, requested_output_path, options_json,
                    stage, progress, review_count, error, queue_position,
                    created_at, updated_at, started_at, completed_at, heartbeat_at
             FROM jobs ORDER BY created_at DESC LIMIT ?",
        )?;
        let mut jobs: Vec<JobRow> = stmt
            .query_map(params![limit as i64], row_to_job)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let mut rev_stmt = conn.prepare(
            "SELECT ranked.job_id, ranked.page_number, count(r.id) review_count
             FROM (
                 SELECT id, job_id, row_number() OVER (PARTITION BY job_id ORDER BY filename) page_number
                 FROM images
             ) ranked
             JOIN regions r ON r.image_id = ranked.id
             WHERE r.status = 'NEEDS_REVIEW'
             GROUP BY ranked.job_id, ranked.page_number
             ORDER BY ranked.page_number",
        )?;
        let mut by_job: HashMap<String, Vec<ReviewPageSummary>> = HashMap::new();
        let rev_rows = rev_stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                ReviewPageSummary {
                    page: r.get(1)?,
                    count: r.get(2)?,
                },
            ))
        })?;
        for row in rev_rows {
            let (jid, summary) = row?;
            by_job.entry(jid).or_default().push(summary);
        }
        for job in &mut jobs {
            job.review_pages = Some(by_job.remove(&job.id).unwrap_or_default());
        }
        Ok(jobs)
    }

    /// Recover jobs left in `PROCESSING` after a crash or unclean shutdown.
    pub fn recover_stale_processing_jobs(&self, stale_after_secs: f64) -> Result<usize> {
        let conn = self.open()?;
        let now = now_unix_f64();
        let cutoff = now - stale_after_secs;
        let changed = conn.execute(
            "UPDATE jobs SET status='QUEUED', stage='QUEUED', updated_at=?
             WHERE status='PROCESSING' AND COALESCE(heartbeat_at, started_at, updated_at) < ?",
            params![now, cutoff],
        )?;
        Ok(changed)
    }

    /// Atomically claim the next queued job honoring `queue_position` and the single-active-job unique index.
    pub fn claim_next_job(&self) -> Result<Option<JobRow>> {
        let mut conn = self.open()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let active: i64 = tx.query_row(
            "SELECT count(*) FROM jobs WHERE status='PROCESSING'",
            [],
            |r| r.get(0),
        )?;
        if active > 0 {
            tx.rollback()?;
            return Ok(None);
        }
        let next_id: Option<String> = tx
            .query_row(
                "SELECT id FROM jobs
                 WHERE status IN ('QUEUED', 'WAITING_RESOURCE')
                 ORDER BY COALESCE(queue_position, created_at), created_at
                 LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(job_id) = next_id else {
            tx.rollback()?;
            return Ok(None);
        };
        let now = now_unix_f64();
        tx.execute(
            "UPDATE jobs SET status='PROCESSING', stage='STARTING', started_at=COALESCE(started_at, ?),
                             heartbeat_at=?, updated_at=?, error=NULL
             WHERE id=?",
            params![now, now, now, job_id],
        )?;
        tx.commit()?;
        self.get_job(&job_id)
    }

    pub fn update_job_progress(&self, job_id: &str, stage: &str, progress: f64) -> Result<()> {
        let conn = self.open()?;
        let now = now_unix_f64();
        conn.execute(
            "UPDATE jobs SET stage=?, progress=?, heartbeat_at=?, updated_at=? WHERE id=?",
            params![stage, progress.clamp(0.0, 1.0), now, now, job_id],
        )?;
        Ok(())
    }

    pub fn mark_job_waiting_resource(&self, job_id: &str, stage: &str, reason: &str) -> Result<()> {
        let conn = self.open()?;
        let now = now_unix_f64();
        conn.execute(
            "UPDATE jobs SET status='WAITING_RESOURCE', stage=?, error=?, updated_at=? WHERE id=?",
            params![stage, reason, now, job_id],
        )?;
        Ok(())
    }

    pub fn finish_job(
        &self,
        job_id: &str,
        status: &str,
        stage: &str,
        progress: f64,
        review_count: i64,
        error: Option<&str>,
    ) -> Result<()> {
        let conn = self.open()?;
        let now = now_unix_f64();
        conn.execute(
            "UPDATE jobs SET status=?, stage=?, progress=?, review_count=?, error=?, completed_at=?, updated_at=?, heartbeat_at=?
             WHERE id=?",
            params![status, stage, progress, review_count, error, now, now, now, job_id],
        )?;
        Ok(())
    }

    pub fn is_job_cancelled(&self, job_id: &str) -> Result<bool> {
        let conn = self.open()?;
        let status: Option<String> = conn
            .query_row("SELECT status FROM jobs WHERE id=?", params![job_id], |r| r.get(0))
            .optional()?;
        Ok(matches!(status.as_deref(), Some("CANCELLED") | None))
    }

    pub fn cancel_job(&self, job_id: &str) -> Result<bool> {
        let conn = self.open()?;
        let now = now_unix_f64();
        let changed = conn.execute(
            "UPDATE jobs
             SET status='CANCELLED',
                 stage=CASE WHEN status='PROCESSING' THEN 'CANCEL_REQUESTED' ELSE 'CANCELLED' END,
                 updated_at=?,
                 completed_at=?
             WHERE id=? AND status IN ('QUEUED', 'WAITING_RESOURCE', 'PROCESSING')",
            params![now, now, job_id],
        )?;
        Ok(changed == 1)
    }

    pub fn reorder_waiting_queue(&self, job_id: &str, mv: QueueMove) -> Result<Option<Vec<QueueOrderEntry>>> {
        let mut conn = self.open()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let status: Option<String> = tx
            .query_row("SELECT status FROM jobs WHERE id=?", params![job_id], |r| r.get(0))
            .optional()?;
        let Some(status) = status else {
            tx.rollback()?;
            return Ok(None);
        };
        if status != "QUEUED" && status != "WAITING_RESOURCE" {
            tx.rollback()?;
            return Err(anyhow!("Hanya job yang masih menunggu bisa diatur urutannya"));
        }
        let ids: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT id FROM jobs WHERE status IN ('QUEUED','WAITING_RESOURCE')
                 ORDER BY COALESCE(queue_position, created_at), created_at",
            )?;
            stmt.query_map([], |r| r.get(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        let entries: Vec<QueueOrderEntry> = ids
            .into_iter()
            .enumerate()
            .map(|(i, id)| QueueOrderEntry { id, position: i })
            .collect();
        let Some(ordered) = reorder_queue_pure(&entries, job_id, mv) else {
            tx.rollback()?;
            return Ok(None);
        };
        let now = now_unix_f64();
        for entry in &ordered {
            tx.execute(
                "UPDATE jobs SET queue_position=?, updated_at=? WHERE id=?",
                params![entry.position as f64, now, entry.id],
            )?;
        }
        tx.commit()?;
        Ok(Some(ordered))
    }

    pub fn persist_page_result(
        &self,
        job_id: &str,
        filename: &str,
        width: u32,
        height: u32,
        final_status: &str,
        output_path: &Path,
        metadata_path: &Path,
        groups: &[DialogueGroup],
        typeset_results: &[TypesetGroupReport],
    ) -> Result<String> {
        let mut conn = self.open()?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let image_id = Uuid::new_v4().to_string();
        let by_id: HashMap<&str, &TypesetGroupReport> =
            typeset_results.iter().map(|r| (r.id.as_str(), r)).collect();

        // Replace any stale image record for the same job+filename on resume.
        tx.execute(
            "DELETE FROM images WHERE job_id=? AND filename=?",
            params![job_id, filename],
        )?;
        tx.execute(
            "INSERT INTO images(id, job_id, filename, width, height, status, output_path, metadata_path, region_count)
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, 0)",
            params![
                image_id,
                job_id,
                filename,
                width as i64,
                height as i64,
                final_status,
                output_path.to_string_lossy().as_ref(),
                metadata_path.to_string_lossy().as_ref(),
            ],
        )?;

        let mut inserted = 0i64;
        for g in groups {
            let Some(ts) = by_id.get(g.id.as_str()) else {
                continue;
            };
            if ts.status == "REMOVED_PROMO" {
                continue;
            }
            let reg_id = Uuid::new_v4().to_string();
            tx.execute(
                "INSERT INTO regions(id, image_id, source_text, translation, bbox_json, status, metadata_json)
                 VALUES(?, ?, ?, ?, ?, ?, ?)",
                params![
                    reg_id,
                    image_id,
                    g.text,
                    g.translation,
                    serde_json::to_string(&ts.bbox)?,
                    ts.status,
                    serde_json::to_string(ts)?,
                ],
            )?;
            inserted += 1;
        }
        tx.execute(
            "UPDATE images SET region_count=? WHERE id=?",
            params![inserted, image_id],
        )?;
        tx.commit()?;
        Ok(image_id)
    }

    pub fn list_images_for_job(&self, job_id: &str) -> Result<Vec<ImageRow>> {
        let conn = self.open()?;
        let mut stmt = conn.prepare(
            "SELECT id, job_id, filename, width, height, status, output_path, metadata_path,
                    region_count, crop_top, crop_bottom, crop_updated_at
             FROM images WHERE job_id=? ORDER BY filename",
        )?;
        let rows = stmt
            .query_map(params![job_id], row_to_image)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_regions_for_image(&self, image_id: &str) -> Result<Vec<RegionRow>> {
        let conn = self.open()?;
        let mut stmt = conn.prepare(
            "SELECT id, image_id, source_text, translation, bbox_json, status, metadata_json
             FROM regions WHERE image_id=? ORDER BY rowid",
        )?;
        let rows = stmt
            .query_map(params![image_id], |r| {
                let bbox_str: String = r.get(4)?;
                let meta_str: String = r.get(6)?;
                Ok(RegionRow {
                    id: r.get(0)?,
                    image_id: r.get(1)?,
                    source_text: r.get(2)?,
                    translation: r.get(3)?,
                    bbox: serde_json::from_str(&bbox_str)
                        .unwrap_or_else(|_| BBox::new(0, 0, 10, 10)),
                    status: r.get(5)?,
                    metadata: serde_json::from_str(&meta_str).unwrap_or_else(|_| json!({})),
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn queue_status_counts(&self) -> Result<HashMap<String, i64>> {
        let conn = self.open()?;
        let mut stmt = conn.prepare("SELECT status, count(*) FROM jobs GROUP BY status")?;
        let mut map = HashMap::new();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (k, v) = row?;
            map.insert(k, v);
        }
        Ok(map)
    }

    pub fn active_processing_summary(&self) -> Result<Option<Value>> {
        let conn = self.open()?;
        conn.query_row(
            "SELECT id, stage, heartbeat_at FROM jobs WHERE status='PROCESSING' LIMIT 1",
            [],
            |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "stage": r.get::<_, String>(1)?,
                    "heartbeat_at": r.get::<_, Option<f64>>(2)?,
                }))
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_comics(&self) -> Result<Vec<ComicRow>> {
        let conn = self.open()?;
        let mut stmt = conn.prepare(
            "SELECT c.id, c.title, c.slug, c.category, c.created_at, c.updated_at,
                    count(DISTINCT ch.id) chapter_count,
                    count(DISTINCT j.id) job_count
             FROM comics c
             LEFT JOIN chapters ch ON ch.comic_id = c.id
             LEFT JOIN jobs j ON json_extract(j.options_json, '$.comic_id') = c.id
             GROUP BY c.id
             ORDER BY c.updated_at DESC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ComicRow {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    slug: r.get(2)?,
                    category: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                    chapter_count: r.get(6)?,
                    job_count: r.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

pub fn reorder_queue_pure(
    entries: &[QueueOrderEntry],
    job_id: &str,
    mv: QueueMove,
) -> Option<Vec<QueueOrderEntry>> {
    let idx = entries.iter().position(|e| e.id == job_id)?;
    let mut next = entries.to_vec();
    let row = next.remove(idx);
    let target = match mv {
        QueueMove::Top => 0,
        QueueMove::Up => idx.saturating_sub(1),
        QueueMove::Down => (idx + 1).min(next.len()),
    };
    next.insert(target, row);
    Some(
        next.into_iter()
            .enumerate()
            .map(|(i, mut e)| {
                e.position = i;
                e
            })
            .collect(),
    )
}

fn row_to_job(r: &rusqlite::Row<'_>) -> rusqlite::Result<JobRow> {
    let opts_raw: String = r.get(5)?;
    let options = serde_json::from_str(&opts_raw).unwrap_or_else(|_| json!({}));
    Ok(JobRow {
        id: r.get(0)?,
        status: r.get(1)?,
        input_path: r.get(2)?,
        output_path: r.get(3)?,
        requested_output_path: r.get(4)?,
        options,
        stage: r.get(6)?,
        progress: r.get(7)?,
        review_count: r.get(8)?,
        error: r.get(9)?,
        queue_position: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
        started_at: r.get(13)?,
        completed_at: r.get(14)?,
        heartbeat_at: r.get(15)?,
        review_pages: None,
    })
}

fn row_to_image(r: &rusqlite::Row<'_>) -> rusqlite::Result<ImageRow> {
    Ok(ImageRow {
        id: r.get(0)?,
        job_id: r.get(1)?,
        filename: r.get(2)?,
        width: r.get(3)?,
        height: r.get(4)?,
        status: r.get(5)?,
        output_path: r.get(6)?,
        metadata_path: r.get(7)?,
        region_count: r.get(8)?,
        crop_top: r.get(9)?,
        crop_bottom: r.get(10)?,
        crop_updated_at: r.get(11)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_init_enqueue_claim_and_reorder() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::new(dir.path().join("translator.sqlite3"));
        db.init().unwrap();

        let j1 = db
            .enqueue_job(Path::new("/tmp/a.png"), Path::new("/tmp/a.zip"), None, &json!({"chapter":"1"}))
            .unwrap();
        let j2 = db
            .enqueue_job(Path::new("/tmp/b.png"), Path::new("/tmp/b.zip"), None, &json!({"chapter":"2"}))
            .unwrap();
        assert_eq!(j1.status, "QUEUED");

        // Move j2 to top
        let reordered = db.reorder_waiting_queue(&j2.id, QueueMove::Top).unwrap().unwrap();
        assert_eq!(reordered[0].id, j2.id);

        // Claim should pick j2 first
        let claimed = db.claim_next_job().unwrap().unwrap();
        assert_eq!(claimed.id, j2.id);
        assert_eq!(claimed.status, "PROCESSING");

        // Second claim while j2 is PROCESSING must return None (enforces concurrency=1)
        assert!(db.claim_next_job().unwrap().is_none());

        db.finish_job(&j2.id, "COMPLETED", "DONE", 1.0, 0, None).unwrap();
        let next = db.claim_next_job().unwrap().unwrap();
        assert_eq!(next.id, j1.id);
    }
}
