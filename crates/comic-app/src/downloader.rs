use crate::pipeline::{PipelineRuntime, SUPPORTED_INPUT_EXTS};
use crate::server::enqueue_chapter_from_local_dir;
use anyhow::{Context, Result, anyhow};
use comic_core::{AppConfig, folder_slug, now_unix_f64};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};
use tracing::{info, warn};
use uuid::Uuid;

const RAW_API_PREFIX: &str = "/api/v1/raw";
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadTask {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comic_id: Option<String>,
    pub title: String,
    pub slug: String,
    pub chapter: String,
    pub source: String,
    pub mode: String,
    pub auto_translate: bool,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_state: Option<String>,
    pub pages: usize,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub started_at: f64,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DownloadRequest {
    pub title: Option<String>,
    pub chapter: Option<String>,
    pub source: Option<String>,
    #[serde(alias = "mangaId")]
    pub manga_id: Option<String>,
    #[serde(alias = "chapterId")]
    pub chapter_id: Option<String>,
    #[serde(default, alias = "comicId")]
    pub comic_id: Option<String>,
    pub mode: Option<String>,
    #[serde(default, alias = "autoTranslate")]
    pub auto_translate: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalChapterEntry {
    pub name: String,
    pub chapter_number: String,
    pub slug: String,
    pub page_count: usize,
    pub total_bytes: u64,
    pub updated_at: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalComicFolder {
    pub slug: String,
    pub title_guess: String,
    pub chapter_count: usize,
    pub total_bytes: u64,
    pub updated_at: f64,
    pub chapters: Vec<LocalChapterEntry>,
}

pub struct DownloaderState {
    http: reqwest::Client,
    tasks: RwLock<Vec<DownloadTask>>,
}

impl DownloaderState {
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(600))
            .build()
            .context("failed to build downloader HTTP client")?;
        Ok(Self {
            http,
            tasks: RwLock::new(Vec::new()),
        })
    }

    pub fn is_configured(cfg: &AppConfig) -> bool {
        !cfg.raw_api_url.trim().is_empty() && !cfg.raw_api_key.trim().is_empty()
    }

    pub fn list_tasks(&self) -> Vec<DownloadTask> {
        self.tasks.read().clone()
    }

    fn upsert_task(&self, task: DownloadTask) {
        let mut guard = self.tasks.write();
        if let Some(existing) = guard.iter_mut().find(|t| t.id == task.id) {
            *existing = task;
        } else {
            guard.insert(0, task);
            if guard.len() > 40 {
                guard.truncate(40);
            }
        }
    }

    fn update_task(&self, id: &str, f: impl FnOnce(&mut DownloadTask)) {
        let mut guard = self.tasks.write();
        if let Some(t) = guard.iter_mut().find(|t| t.id == id) {
            f(t);
            t.updated_at = now_unix_f64();
        }
    }

    async fn raw_get_json(&self, cfg: &AppConfig, path_and_query: &str) -> Result<Value> {
        if !Self::is_configured(cfg) {
            return Err(anyhow!(
                "RAW_API_URL / RAW_API_KEY belum terkonfigurasi (cek raw.env atau environment)"
            ));
        }
        let url = format!("{}{}", cfg.raw_api_url.trim_end_matches('/'), path_and_query);
        let resp = self
            .http
            .get(&url)
            .header("X-API-Key", &cfg.raw_api_key)
            .header("Accept", "application/json")
            .timeout(Duration::from_secs(60))
            .send()
            .await
            .with_context(|| format!("gagal menghubungi RAW API ({path_and_query})"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let parsed: Value = serde_json::from_str(&text)
            .unwrap_or_else(|_| json!({ "raw": text.chars().take(240).collect::<String>() }));
        if !status.is_success() {
            let detail = parsed
                .get("detail")
                .and_then(|v| v.as_str())
                .or_else(|| parsed.get("error").and_then(|v| v.as_str()))
                .unwrap_or(text.as_str());
            return Err(anyhow!("RAW API HTTP {}: {}", status.as_u16(), detail));
        }
        Ok(parsed)
    }

    async fn raw_post_json(&self, cfg: &AppConfig, path: &str, body: &Value) -> Result<Value> {
        if !Self::is_configured(cfg) {
            return Err(anyhow!(
                "RAW_API_URL / RAW_API_KEY belum terkonfigurasi (cek raw.env atau environment)"
            ));
        }
        let url = format!("{}{}", cfg.raw_api_url.trim_end_matches('/'), path);
        let resp = self
            .http
            .post(&url)
            .header("X-API-Key", &cfg.raw_api_key)
            .header("Accept", "application/json")
            .json(body)
            .timeout(Duration::from_secs(90))
            .send()
            .await
            .with_context(|| format!("gagal POST ke RAW API ({path})"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let parsed: Value = serde_json::from_str(&text)
            .unwrap_or_else(|_| json!({ "raw": text.chars().take(240).collect::<String>() }));
        if !status.is_success() {
            let detail = parsed
                .get("detail")
                .and_then(|v| v.as_str())
                .or_else(|| parsed.get("error").and_then(|v| v.as_str()))
                .unwrap_or(text.as_str());
            return Err(anyhow!("RAW API HTTP {}: {}", status.as_u16(), detail));
        }
        Ok(parsed)
    }

    pub async fn fetch_sources(&self, cfg: &AppConfig) -> Result<Value> {
        let mut res = self
            .raw_get_json(cfg, &format!("{RAW_API_PREFIX}/sources"))
            .await?;
        if let Some(obj) = res.as_object_mut() {
            obj.insert("configured".into(), json!(true));
            obj.insert(
                "downloads_dir".into(),
                json!(cfg.raw_downloads_dir.to_string_lossy().to_string()),
            );
        }
        Ok(res)
    }

    pub async fn search(&self, cfg: &AppConfig, query: &str, source: &str) -> Result<Value> {
        let q = url_encode(query);
        let src = url_encode(source);
        self.raw_get_json(
            cfg,
            &format!("{RAW_API_PREFIX}/search?q={q}&source={src}"),
        )
        .await
    }

    pub async fn chapters(&self, cfg: &AppConfig, source: &str, manga_id: &str) -> Result<Value> {
        let src = url_encode(source);
        let mid = url_encode(manga_id);
        self.raw_get_json(
            cfg,
            &format!("{RAW_API_PREFIX}/chapters?source={src}&manga_id={mid}"),
        )
        .await
    }

    pub fn spawn_download(rt: Arc<PipelineRuntime>, req: DownloadRequest) -> DownloadTask {
        let requested_comic_id = req
            .comic_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let resolved_book =
            requested_comic_id.and_then(|cid| crate::server::resolve_comic_book_identity(&rt, cid));
        let (comic_id, title, slug) = if let Some((cid, b_title, b_slug)) = resolved_book {
            (Some(cid), b_title, b_slug)
        } else {
            let t = req
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("manga")
                .to_string();
            let s = folder_slug(&t, "tanpa-judul");
            (None, t, s)
        };
        let chapter = req
            .chapter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("latest")
            .to_string();
        let source = req
            .source
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("auto")
            .to_string();
        let mode = match req.mode.as_deref().map(str::trim) {
            Some("joined") => "joined".to_string(),
            _ => "original".to_string(),
        };
        let now = now_unix_f64();
        let task = DownloadTask {
            id: Uuid::new_v4().to_string(),
            comic_id: comic_id.clone(),
            title: title.clone(),
            slug: slug.clone(),
            chapter: chapter.clone(),
            source: source.clone(),
            mode: mode.clone(),
            auto_translate: req.auto_translate,
            state: "FETCHING".to_string(),
            upstream_state: None,
            pages: 0,
            bytes: 0,
            dir: None,
            job_id: None,
            error: None,
            started_at: now,
            updated_at: now,
        };
        rt.downloader.upsert_task(task.clone());

        let task_id = task.id.clone();
        let rt_bg = rt.clone();
        tokio::spawn(async move {
            if let Err(err) = run_download_task(
                rt_bg.clone(),
                &task_id,
                req,
                comic_id,
                title,
                slug,
                chapter,
                mode,
            )
            .await
            {
                warn!(task_id = %task_id, error = %err, "RAW download task failed");
                rt_bg.downloader.update_task(&task_id, |t| {
                    t.state = "FAILED".to_string();
                    t.error = Some(err.to_string());
                });
            }
        });

        task
    }
}

async fn run_download_task(
    rt: Arc<PipelineRuntime>,
    task_id: &str,
    req: DownloadRequest,
    comic_id: Option<String>,
    title: String,
    slug: String,
    chapter: String,
    mode: String,
) -> Result<()> {
    let mut body = serde_json::Map::new();
    body.insert("mode".into(), json!(mode));
    if let Some(mid) = req.manga_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        body.insert("manga_id".into(), json!(mid));
        if let Some(cid) = req.chapter_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            body.insert("chapter_id".into(), json!(cid));
        }
    }
    if let Some(t) = req.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        body.insert("title".into(), json!(t));
    }
    if let Some(ch) = req.chapter.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        body.insert("chapter".into(), json!(ch));
    }
    if let Some(src) = req
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
    {
        body.insert("source".into(), json!(src));
    }

    let fetch_res = rt
        .downloader
        .raw_post_json(&rt.cfg, &format!("{RAW_API_PREFIX}/fetch"), &Value::Object(body))
        .await?;

    let token = fetch_res
        .get("token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("RAW API /fetch tidak mengembalikan token"))?
        .to_string();
    let resolved_source = fetch_res
        .get("source")
        .and_then(|v| v.as_str())
        .map(str::to_string);

    rt.downloader.update_task(task_id, |t| {
        t.state = "POLLING".to_string();
        if let Some(src) = resolved_source {
            t.source = src;
        }
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(900);
    let download_url: String = loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(anyhow!("Timeout menunggu paket RAW READY (15 menit)"));
        }
        let st = rt
            .downloader
            .raw_get_json(&rt.cfg, &format!("{RAW_API_PREFIX}/status/{token}"))
            .await?;
        let state_str = st
            .get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("UNKNOWN")
            .to_string();
        rt.downloader.update_task(task_id, |t| {
            t.upstream_state = Some(state_str.clone());
        });
        if state_str == "READY" {
            let dl_obj = st.get("download").and_then(|v| v.as_object());
            let chosen = dl_obj
                .and_then(|m| m.get(&mode).and_then(|v| v.as_str()))
                .or_else(|| dl_obj.and_then(|m| m.get("original").and_then(|v| v.as_str())))
                .ok_or_else(|| anyhow!("URL unduh tidak ada pada status READY"))?;
            break chosen.to_string();
        }
        if state_str == "FAILED" {
            let err_msg = st
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("RAW upstream FAILED");
            return Err(anyhow!("Paket RAW gagal: {err_msg}"));
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    };

    rt.downloader.update_task(task_id, |t| {
        t.state = "DOWNLOADING".to_string();
    });

    let full_dl_url = if download_url.starts_with("http://") || download_url.starts_with("https://") {
        download_url
    } else {
        format!("{}{}", rt.cfg.raw_api_url.trim_end_matches('/'), download_url)
    };

    let mut zip_bytes: Option<Vec<u8>> = None;
    let mut last_err = String::new();
    for attempt in 1..=3 {
        match rt
            .downloader
            .http
            .get(&full_dl_url)
            .header("X-API-Key", &rt.cfg.raw_api_key)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(b) if !b.is_empty() => {
                    zip_bytes = Some(b.to_vec());
                    break;
                }
                Ok(_) => last_err = "ZIP unduhan kosong".to_string(),
                Err(e) => last_err = e.to_string(),
            },
            Ok(resp) => last_err = format!("HTTP {}", resp.status().as_u16()),
            Err(e) => last_err = e.to_string(),
        }
        if attempt < 3 {
            tokio::time::sleep(Duration::from_secs(4)).await;
        }
    }
    let zip_bytes = zip_bytes.ok_or_else(|| anyhow!("Gagal mengunduh ZIP RAW: {last_err}"))?;

    rt.downloader.update_task(task_id, |t| {
        t.state = "EXTRACTING".to_string();
    });

    let chapter_label = sanitize_chapter_label(&chapter);
    let out_dir = rt
        .cfg
        .raw_downloads_dir
        .join(&slug)
        .join(format!("chapter-{chapter_label}"));
    let out_dir_clone = out_dir.clone();

    let (pages, total_bytes) = tokio::task::spawn_blocking(move || -> Result<(usize, u64)> {
        std::fs::create_dir_all(&out_dir_clone)?;
        let cursor = std::io::Cursor::new(zip_bytes);
        let mut archive = zip::ZipArchive::new(cursor).context("ZIP RAW tidak valid")?;
        let mut extracted_count = 0usize;
        let mut bytes_sum = 0u64;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            if entry.is_dir() {
                continue;
            }
            let Some(enclosed) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
                continue;
            };
            let Some(fname) = enclosed.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if fname.starts_with('.') || fname.contains("__MACOSX") {
                continue;
            }
            let dest = out_dir_clone.join(fname);
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            if buf.is_empty() {
                continue;
            }
            std::fs::write(&dest, &buf)?;
            bytes_sum += buf.len() as u64;
            extracted_count += 1;
        }
        Ok((extracted_count, bytes_sum))
    })
    .await??;

    if pages == 0 {
        return Err(anyhow!("ZIP RAW tidak berisi file gambar"));
    }

    info!(
        task_id = %task_id,
        dir = %out_dir.display(),
        pages,
        bytes = total_bytes,
        "RAW chapter downloaded & extracted"
    );

    let mut created_job_id: Option<String> = None;
    if req.auto_translate {
        rt.downloader.update_task(task_id, |t| {
            t.state = "ENQUEUING".to_string();
            t.pages = pages;
            t.bytes = total_bytes;
            t.dir = Some(out_dir.to_string_lossy().to_string());
        });
        let job = enqueue_chapter_from_local_dir(
            &rt,
            &out_dir,
            &title,
            &chapter_label,
            None,
            Some(&mode),
            comic_id.as_deref(),
        )?;
        created_job_id = Some(job.id);
    }

    rt.downloader.update_task(task_id, |t| {
        t.state = "COMPLETED".to_string();
        t.pages = pages;
        t.bytes = total_bytes;
        t.dir = Some(out_dir.to_string_lossy().to_string());
        t.job_id = created_job_id;
    });
    Ok(())
}

/// Scan `<downloads_dir>/<slug>/<chapter-*>` and return structured local comic downloads.
pub fn list_local_downloads(downloads_dir: &Path) -> Vec<LocalComicFolder> {
    let Ok(entries) = std::fs::read_dir(downloads_dir) else {
        return Vec::new();
    };
    let mut comics = Vec::new();
    for ent in entries.flatten() {
        let path = ent.path();
        if !path.is_dir() {
            continue;
        }
        let slug = ent.file_name().to_string_lossy().to_string();
        if slug.starts_with('.') {
            continue;
        }
        let mut chapters = Vec::new();
        let Ok(sub_entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for sub in sub_entries.flatten() {
            let ch_path = sub.path();
            if !ch_path.is_dir() {
                continue;
            }
            let ch_name = sub.file_name().to_string_lossy().to_string();
            if ch_name.starts_with('.') {
                continue;
            }
            let (page_count, total_bytes, latest_mtime) = inspect_image_dir(&ch_path);
            if page_count == 0 {
                continue;
            }
            let ch_num = ch_name
                .strip_prefix("chapter-")
                .or_else(|| ch_name.strip_prefix("ch-"))
                .unwrap_or(&ch_name)
                .to_string();
            chapters.push(LocalChapterEntry {
                name: ch_name,
                chapter_number: ch_num,
                slug: slug.clone(),
                page_count,
                total_bytes,
                updated_at: latest_mtime,
            });
        }
        if chapters.is_empty() {
            continue;
        }
        chapters.sort_by(|a, b| natural_cmp(&b.chapter_number, &a.chapter_number));
        let total_bytes: u64 = chapters.iter().map(|c| c.total_bytes).sum();
        let updated_at = chapters
            .iter()
            .map(|c| c.updated_at)
            .fold(0.0f64, f64::max);
        comics.push(LocalComicFolder {
            title_guess: slug_to_title(&slug),
            chapter_count: chapters.len(),
            total_bytes,
            updated_at,
            slug,
            chapters,
        });
    }
    comics.sort_by(|a, b| {
        b.updated_at
            .total_cmp(&a.updated_at)
            .then_with(|| a.slug.cmp(&b.slug))
    });
    comics
}

/// Safely resolve `<downloads_dir>/<slug>/<chapter_dir>` preventing any path traversal.
pub fn resolve_local_chapter_dir(
    downloads_dir: &Path,
    slug: &str,
    chapter_dir: &str,
) -> Result<PathBuf> {
    if !is_safe_segment(slug) || !is_safe_segment(chapter_dir) {
        return Err(anyhow!("Nama folder slug/chapter tidak valid"));
    }
    let path = downloads_dir.join(slug).join(chapter_dir);
    if !path.is_dir() {
        return Err(anyhow!("Folder raw tidak ditemukan: {slug}/{chapter_dir}"));
    }
    Ok(path)
}

pub fn delete_local_download(
    downloads_dir: &Path,
    slug: &str,
    chapter_dir: Option<&str>,
) -> Result<()> {
    if !is_safe_segment(slug) {
        return Err(anyhow!("Slug tidak valid"));
    }
    let target = if let Some(ch) = chapter_dir.filter(|s| !s.trim().is_empty()) {
        if !is_safe_segment(ch) {
            return Err(anyhow!("Nama folder chapter tidak valid"));
        }
        downloads_dir.join(slug).join(ch)
    } else {
        downloads_dir.join(slug)
    };
    if !target.exists() {
        return Err(anyhow!("Folder tidak ditemukan"));
    }
    std::fs::remove_dir_all(&target)?;
    // Clean up empty parent comic folder if last chapter was deleted
    if chapter_dir.is_some() {
        let parent = downloads_dir.join(slug);
        if parent
            .read_dir()
            .map(|mut rd| rd.next().is_none())
            .unwrap_or(false)
        {
            let _ = std::fs::remove_dir(&parent);
        }
    }
    Ok(())
}

fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains('/')
        && !seg.contains('\\')
        && !seg.contains('\0')
}

fn inspect_image_dir(dir: &Path) -> (usize, u64, f64) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    let mut latest = 0.0f64;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            if !p.is_file() {
                continue;
            }
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !SUPPORTED_INPUT_EXTS.contains(&ext.as_str()) {
                continue;
            }
            count += 1;
            if let Ok(meta) = ent.metadata() {
                bytes += meta.len();
                if let Ok(mt) = meta.modified() {
                    if let Ok(dur) = mt.duration_since(UNIX_EPOCH) {
                        latest = latest.max(dur.as_secs_f64());
                    }
                }
            }
        }
    }
    (count, bytes, latest)
}

pub fn slug_to_title(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|s| !s.is_empty())
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn sanitize_chapter_label(ch: &str) -> String {
    let cleaned: String = ch
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "latest".to_string()
    } else {
        trimmed.to_string()
    }
}

fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else if b == b' ' {
            out.push_str("%20");
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Natural numeric-aware comparator (`chapter-2` < `chapter-10`, `001.webp` < `002.webp`).
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let i0 = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let j0 = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let na: u128 = std::str::from_utf8(&ab[i0..i])
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let nb: u128 = std::str::from_utf8(&bb[j0..j])
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            match na.cmp(&nb) {
                Ordering::Equal => {}
                ord => return ord,
            }
        } else {
            let ca = ab[i].to_ascii_lowercase();
            let cb = bb[j].to_ascii_lowercase();
            match ca.cmp(&cb) {
                Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                ord => return ord,
            }
        }
    }
    ab.len().cmp(&bb.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_cmp_orders_chapters_numerically() {
        let mut v = vec!["10", "2", "1", "27", "2.5"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["1", "2", "2.5", "10", "27"]);
    }

    #[test]
    fn safe_segment_rejects_path_traversal() {
        assert!(is_safe_segment("the-devil-and-the-ice-witch"));
        assert!(is_safe_segment("chapter-27"));
        assert!(!is_safe_segment("../etc"));
        assert!(!is_safe_segment("a/b"));
        assert!(!is_safe_segment(".."));
    }
}
