use crate::cleanup;
use crate::pipeline::{PipelineRuntime, SUPPORTED_INPUT_EXTS};
use anyhow::Result;
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path as AxumPath, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use comic_branding::{
    PageCrop, build_chapter_webp_archive, export_single_page_download, render_preview_jpeg,
};
use comic_core::{
    BBox, ImageRow,
    db::QueueMove,
    folder_slug, now_unix_f64,
    resource::SystemSnapshot,
};
use comic_translate::ComicMemory;
use comic_typeset::{FontStyle, SingleRegionRenderParams, TextAlign};
use rusqlite::{OptionalExtension, params};
use rust_embed::Embed;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower_http::cors::CorsLayer;
use tracing::{info, warn};
use uuid::Uuid;

#[derive(Embed)]
#[folder = "../../frontend/build"]
struct FrontendAssets;

const SESSION_COOKIE_NAME: &str = "ryu_session";

type AppState = Arc<PipelineRuntime>;

pub async fn run_server(runtime: Arc<PipelineRuntime>) -> Result<()> {
    std::fs::create_dir_all(&runtime.cfg.jobs_dir)?;
    std::fs::create_dir_all(&runtime.cfg.incoming_dir)?;
    std::fs::create_dir_all(&runtime.cfg.memory_dir)?;
    std::fs::create_dir_all(&runtime.cfg.memory_analysis_dir)?;

    let app = build_router(runtime.clone());
    let addr = format!("{}:{}", runtime.cfg.api_host, runtime.cfg.api_port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    info!("Ryukomik Comic-Auto Rust + SvelteKit server listening on http://{addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

pub fn build_router(runtime: Arc<PipelineRuntime>) -> Router {
    let api_routes = Router::new()
        .route("/system/status", get(get_system_status))
        .route("/system/cleanup", post(post_system_cleanup))
        .route("/settings", get(get_settings).patch(patch_settings))
        .route("/settings/test-translator", post(post_test_translator))
        .route("/comics", get(get_comics).post(post_comic))
        .route(
            "/comics/{comic_id}",
            patch(patch_comic).delete(delete_comic),
        )
        .route("/comics/{comic_id}/cover", get(get_comic_cover))
        .route(
            "/comics/{comic_id}/deletion-preview",
            get(get_comic_deletion_preview),
        )
        .route(
            "/comics/{comic_id}/chapters",
            get(get_comic_chapters).post(post_comic_chapter),
        )
        .route(
            "/comics/{comic_id}/memory",
            get(get_comic_memory).put(put_comic_memory),
        )
        .route(
            "/comics/{comic_id}/raw-link",
            get(get_comic_raw_link)
                .put(put_comic_raw_link)
                .delete(delete_comic_raw_link),
        )
        .route("/memory/{slug}", get(get_slug_memory).put(put_slug_memory))
        .route("/chapters/merged/images", get(get_merged_chapter_images))
        .route("/chapters/merged/download", get(get_merged_chapter_download))
        .route(
            "/chapters/{chapter_id}",
            get(get_chapter_preview).delete(delete_chapter),
        )
        .route("/queue", get(get_queue))
        .route("/jobs", get(get_jobs).post(post_job))
        .route("/jobs/{job_id}", get(get_job).delete(delete_job))
        .route("/jobs/{job_id}/cancel", post(post_cancel_job))
        .route("/jobs/{job_id}/queue", post(post_reorder_job))
        .route("/jobs/{job_id}/images", get(get_job_images))
        .route("/jobs/{job_id}/download", get(get_job_download))
        .route("/images/{image_id}/preview", get(get_image_preview))
        .route(
            "/images/{image_id}/regions",
            get(get_image_regions).post(post_image_region),
        )
        .route("/images/{image_id}/crop", patch(patch_image_crop))
        .route("/images/{image_id}/render", post(post_image_render))
        .route("/images/{image_id}/download", get(get_image_download))
        .route(
            "/regions/{region_id}",
            patch(patch_region).delete(delete_region),
        )
        .route("/models/unload", post(post_unload_models))
        .route("/downloader/sources", get(get_downloader_sources))
        .route("/downloader/search", get(get_downloader_search))
        .route("/downloader/chapters", get(get_downloader_chapters))
        .route("/downloader/tasks", get(get_downloader_tasks))
        .route("/downloader/download", post(post_downloader_download))
        .route(
            "/downloader/local",
            get(get_downloader_local).delete(delete_downloader_local),
        )
        .route(
            "/downloader/enqueue-local",
            post(post_downloader_enqueue_local),
        )
        .layer(middleware::from_fn_with_state(
            runtime.clone(),
            bearer_auth_middleware,
        ));

    Router::new()
        .route("/", get(serve_index))
        .route("/health", get(get_health))
        .nest("/api", api_routes)
        .fallback(get(serve_static_or_spa))
        .layer(DefaultBodyLimit::max(256 * 1024 * 1024))
        .layer(CorsLayer::permissive())
        .with_state(runtime)
}

async fn serve_index(State(rt): State<AppState>) -> Response {
    serve_spa_index(&rt)
}

async fn serve_static_or_spa(State(rt): State<AppState>, req: Request) -> Response {
    let raw_path = req.uri().path().trim_start_matches('/');
    if !raw_path.is_empty() {
        if let Some(file) = FrontendAssets::get(raw_path) {
            let mime = mime_guess::from_path(raw_path).first_or_octet_stream();
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, mime.as_ref().parse().unwrap());
            if raw_path.starts_with("_app/immutable/") {
                headers.insert(
                    header::CACHE_CONTROL,
                    "public, max-age=31536000, immutable".parse().unwrap(),
                );
            } else {
                headers.insert(header::CACHE_CONTROL, "no-cache".parse().unwrap());
            }
            return (headers, Body::from(file.data.into_owned())).into_response();
        }
    }
    serve_spa_index(&rt)
}

fn serve_spa_index(rt: &PipelineRuntime) -> Response {
    let html = FrontendAssets::get("index.html")
        .map(|f| f.data.into_owned())
        .unwrap_or_else(|| b"<h1>Frontend build missing</h1>".to_vec());
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, "text/html; charset=utf-8".parse().unwrap());
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    // Auto-issue HttpOnly session cookie so the SvelteKit Studio UI works immediately
    // with zero Unauthorized errors while preserving Bearer token auth for external API callers.
    if let Some(ref token) = rt.cfg.api_token {
        let cookie = format!(
            "{SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000"
        );
        if let Ok(hv) = cookie.parse() {
            headers.insert(header::SET_COOKIE, hv);
        }
    }
    (headers, Body::from(html)).into_response()
}

async fn get_health(State(rt): State<AppState>) -> Json<Value> {
    let snap = SystemSnapshot::capture();
    let active_model = rt
        .db
        .get_setting("ninerouter_model", &rt.cfg.ninerouter_model)
        .unwrap_or_else(|_| rt.cfg.ninerouter_model.clone());
    let fallback_models: Vec<String> = rt
        .db
        .get_setting(
            "ninerouter_fallback_models",
            &rt.cfg.ninerouter_fallback_models.join(","),
        )
        .unwrap_or_else(|_| rt.cfg.ninerouter_fallback_models.join(","))
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    Json(json!({
        "status": "ok",
        "engine": "comic-auto-rs",
        "version": env!("CARGO_PKG_VERSION"),
        "git_commit": option_env!("GIT_COMMIT_HASH").unwrap_or("unknown"),
        "translation_model": active_model,
        "fallback_models": fallback_models,
        "ui": "sveltekit-embedded",
        "ocr_models_present": rt.ocr.models_present(),
        "ko_ocr_model_present": rt.ocr.ko_model_present(),
        "ctd_model_present": rt.ocr.ctd_model_present(),
        "lama_model_present": rt.clean.lama_model_present(),
        "migan_model_present": rt.clean.migan_model_present(),
        "ocr_detector_mode": rt.ocr.detector_mode().as_str(),
        "inpaint_backend": rt.clean.preferred_backend().as_str(),
        "process_rss_mb": (snap.process_rss_mb * 10.0).round() / 10.0,
    }))
}

async fn bearer_auth_middleware(
    State(rt): State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    if let Some(ref expected) = rt.cfg.api_token {
        let auth_hdr = req
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let cookie_ok = req
            .headers()
            .get(header::COOKIE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|raw| {
                raw.split(';')
                    .map(|c| c.trim())
                    .filter_map(|c| c.strip_prefix(&format!("{SESSION_COOKIE_NAME}=")))
                    .any(|val| val == expected)
            });
        let query_ok = req
            .uri()
            .query()
            .and_then(|q| {
                q.split('&')
                    .find_map(|kv| kv.strip_prefix("token="))
            })
            .is_some_and(|t| t == expected);
        if auth_hdr != format!("Bearer {expected}") && !cookie_ok && !query_ok {
            return (StatusCode::UNAUTHORIZED, Json(json!({"error": "Unauthorized"})))
                .into_response();
        }
    }
    next.run(req).await
}

fn api_err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

// ── System & Settings ──────────────────────────────────────────────────────

async fn get_system_status(State(rt): State<AppState>) -> Response {
    let snap = SystemSnapshot::capture();
    let queue = rt.db.queue_status_counts().unwrap_or_default();
    let processing = rt.db.active_processing_summary().ok().flatten();
    let retention_days = rt
        .db
        .get_setting("auto_cleanup_days", "7")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(7)
        .clamp(1, 365);
    let disk = cleanup::estimate_disk_usage(&rt.db, &rt.cfg.jobs_dir, retention_days, 5);
    Json(json!({
        "cpu": {
            "cores": snap.cpu_cores,
            "loadAverage": snap.load_avg,
        },
        "memory": {
            "total": snap.total_ram_bytes,
            "available": snap.available_ram_bytes,
            "processRssMb": (snap.process_rss_mb * 10.0).round() / 10.0,
        },
        "disk": {
            "jobsBytes": disk.jobs_bytes,
            "reclaimableBytes": disk.reclaimable_bytes,
            "availableBytes": disk.available_bytes,
        },
        "models": {
            "ocrReady": rt.ocr.models_present(),
            "koOcrReady": rt.ocr.ko_model_present(),
            "ctdReady": rt.ocr.ctd_model_present(),
            "lamaReady": rt.clean.lama_model_present(),
            "miganReady": rt.clean.migan_model_present(),
            "ocrDetectorMode": rt.ocr.detector_mode().as_str(),
            "inpaintBackend": rt.clean.preferred_backend().as_str(),
        },
        "worker": {
            "status": if processing.is_some() { "processing" } else { "idle" },
            "job": processing,
        },
        "queue": queue,
        "engine": "comic-auto-rs",
    }))
    .into_response()
}

#[derive(Deserialize, Default)]
struct CleanupBody {
    #[serde(rename = "retentionDays")]
    retention_days: Option<u64>,
    #[serde(rename = "pruneAllCleaned")]
    prune_all_cleaned: Option<bool>,
}

async fn post_system_cleanup(
    State(rt): State<AppState>,
    body: Option<Json<CleanupBody>>,
) -> Response {
    let payload = body.map(|b| b.0).unwrap_or_default();
    let retention_days = payload
        .retention_days
        .or_else(|| {
            rt.db
                .get_setting("auto_cleanup_days", "7")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
        })
        .unwrap_or(7)
        .clamp(1, 365);
    let prune_all_cleaned = payload.prune_all_cleaned.unwrap_or(false);
    match cleanup::run_disk_cleanup(
        &rt.db,
        &rt.cfg.jobs_dir,
        retention_days,
        5,
        prune_all_cleaned,
    ) {
        Ok(report) => Json(report).into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn post_unload_models(State(rt): State<AppState>) -> Json<Value> {
    rt.ocr.force_unload();
    rt.clean.force_unload();
    let snap = SystemSnapshot::capture();
    Json(json!({
        "ok": true,
        "process_rss_mb": (snap.process_rss_mb * 10.0).round() / 10.0,
    }))
}

async fn get_settings(State(rt): State<AppState>) -> Response {
    match rt.db.list_settings() {
        Ok(rows) => {
            let visible: Vec<_> = rows
                .into_iter()
                .filter(|r| {
                    !r.key.starts_with("comic_raw_link:") && !r.key.starts_with("comic_raw_lang:")
                })
                .collect();
            Json(visible).into_response()
        }
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn patch_settings(
    State(rt): State<AppState>,
    Json(body): Json<HashMap<String, Value>>,
) -> Response {
    let re_text = regex::Regex::new(r"^[A-Za-z0-9._,/:~\-]+$").unwrap();
    for (key, raw) in body {
        match key.as_str() {
            "minimum_free_ram_mb" | "poll_interval_seconds" => {
                let num = raw
                    .as_f64()
                    .or_else(|| raw.as_str().and_then(|s| s.parse::<f64>().ok()));
                let Some(val) = num.filter(|v| v.is_finite() && *v > 0.0) else {
                    return api_err(StatusCode::BAD_REQUEST, format!("Invalid value for {key}"));
                };
                if let Err(e) = rt.db.set_setting(&key, &val.to_string()) {
                    return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                }
            }
            "auto_cleanup_days" => {
                let num = raw
                    .as_f64()
                    .or_else(|| raw.as_str().and_then(|s| s.parse::<f64>().ok()));
                let Some(val) = num
                    .filter(|v| v.is_finite() && *v >= 1.0 && *v <= 365.0)
                    .map(|v| v.round() as u64)
                else {
                    return api_err(
                        StatusCode::BAD_REQUEST,
                        "auto_cleanup_days must be between 1 and 365",
                    );
                };
                if let Err(e) = rt.db.set_setting(&key, &val.to_string()) {
                    return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                }
            }
            "auto_cleanup_enabled" | "vision_context_enabled" => {
                let parsed = match &raw {
                    Value::Bool(b) => Some(*b),
                    Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                        "true" | "1" | "yes" | "on" => Some(true),
                        "false" | "0" | "no" | "off" => Some(false),
                        _ => None,
                    },
                    _ => None,
                };
                let Some(val) = parsed else {
                    return api_err(
                        StatusCode::BAD_REQUEST,
                        format!("{key} must be true or false"),
                    );
                };
                if let Err(e) = rt.db.set_setting(&key, if val { "true" } else { "false" }) {
                    return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                }
            }
            "ocr_detector_mode" => {
                let val = raw.as_str().unwrap_or("").trim().to_ascii_lowercase();
                if !matches!(val.as_str(), "auto" | "hybrid" | "ctd" | "ppocr") {
                    return api_err(
                        StatusCode::BAD_REQUEST,
                        "ocr_detector_mode must be auto, hybrid, ctd, or ppocr",
                    );
                }
                if let Err(e) = rt.db.set_setting(&key, &val) {
                    return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                }
                rt.ocr
                    .set_detector_mode(comic_ocr::OcrDetectorMode::from_str_lossy(&val));
            }
            "default_raw_language" => {
                let val = raw.as_str().unwrap_or("").trim().to_ascii_lowercase();
                if !matches!(val.as_str(), "auto" | "en" | "ko" | "ja" | "zh") {
                    return api_err(
                        StatusCode::BAD_REQUEST,
                        "default_raw_language must be auto, en, ko, ja, or zh",
                    );
                }
                if let Err(e) = rt.db.set_setting(&key, &val) {
                    return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                }
            }
            "inpaint_backend" => {
                let val = raw.as_str().unwrap_or("").trim().to_ascii_lowercase();
                if !matches!(val.as_str(), "auto" | "migan" | "lama") {
                    return api_err(
                        StatusCode::BAD_REQUEST,
                        "inpaint_backend must be auto, migan, or lama",
                    );
                }
                if let Err(e) = rt.db.set_setting(&key, &val) {
                    return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                }
                rt.clean
                    .set_preferred_backend(comic_clean::InpaintBackend::from_str_lossy(&val));
            }
            "ninerouter_model" | "ninerouter_fallback_models" | "vision_model" => {
                let val = raw.as_str().unwrap_or("").trim().to_string();
                if val.is_empty() || val.len() > 500 || !re_text.is_match(&val) {
                    return api_err(StatusCode::BAD_REQUEST, format!("Invalid value for {key}"));
                }
                if let Err(e) = rt.db.set_setting(&key, &val) {
                    return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
                }
            }
            _ => {
                return api_err(
                    StatusCode::BAD_REQUEST,
                    format!("Setting is not editable: {key}"),
                );
            }
        }
    }
    get_settings(State(rt)).await
}

#[derive(Deserialize)]
struct TestTranslatorBody {
    model: Option<String>,
}

async fn post_test_translator(
    State(rt): State<AppState>,
    Json(body): Json<TestTranslatorBody>,
) -> Response {
    let model = body.model.unwrap_or_default().trim().to_string();
    let re = regex::Regex::new(r"^[A-Za-z0-9._/\-]+$").unwrap();
    if model.is_empty() || model.len() > 120 || !re.is_match(&model) {
        return api_err(StatusCode::BAD_REQUEST, "Model tidak valid");
    }
    match rt.translator.test_ninerouter_model(&model).await {
        Ok(()) => Json(json!({ "ok": true, "model": model })).into_response(),
        Err(e) => api_err(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

// ── Comics & Chapters ──────────────────────────────────────────────────────

fn slug_match_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Find an existing comic book by `comic_id` or apostrophe-insensitive `slug_match_key`,
/// or automatically insert a new book into `comics` so every worked comic appears on Rak Komik.
fn ensure_comic_book_for_job(
    conn: &rusqlite::Connection,
    title: &str,
    title_slug: &str,
    explicit_comic_id: Option<&str>,
    activity_ts: f64,
) -> Option<String> {
    let ts = if activity_ts > 0.0 { activity_ts } else { now_unix_f64() };
    if let Some(cid) = explicit_comic_id.map(str::trim).filter(|s| !s.is_empty()) {
        let exists: Option<String> = conn
            .query_row("SELECT id FROM comics WHERE id=?", params![cid], |r| r.get(0))
            .optional()
            .unwrap_or(None);
        if let Some(id) = exists {
            let _ = conn.execute(
                "UPDATE comics SET updated_at = MAX(updated_at, ?) WHERE id=?",
                params![ts, id],
            );
            return Some(id);
        }
    }

    let clean_title = title.trim();
    let slug = folder_slug(
        if title_slug.trim().is_empty() { clean_title } else { title_slug },
        "komik",
    );
    let target_key = slug_match_key(&slug);
    if clean_title.is_empty()
        || clean_title.eq_ignore_ascii_case("tanpa judul")
        || target_key.is_empty()
        || target_key == "tanpajudul"
    {
        return None;
    }

    if let Ok(mut stmt) = conn.prepare("SELECT id, slug FROM comics") {
        if let Ok(iter) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (cid, cslug) in iter.flatten() {
                if slug_match_key(&cslug) == target_key {
                    let _ = conn.execute(
                        "UPDATE comics SET updated_at = MAX(updated_at, ?) WHERE id=?",
                        params![ts, cid],
                    );
                    return Some(cid);
                }
            }
        }
    }

    let id = Uuid::new_v4().to_string();
    let _ = conn.execute(
        "INSERT OR IGNORE INTO comics(id, title, slug, category, created_at, updated_at) VALUES(?,?,?,?,?,?)",
        params![id, clean_title, slug, "manhwa", ts, ts],
    );
    conn.query_row("SELECT id FROM comics WHERE slug=?", params![slug], |r| r.get(0))
        .optional()
        .unwrap_or(Some(id))
}

async fn get_comics(State(rt): State<AppState>) -> Response {
    // Enrich each comic with jobs matched by comic_id OR normalized title_slug,
    // and auto-register any worked comic from `jobs` that doesn't have a book row yet.
    let mut jobs_by_key: HashMap<String, (std::collections::HashSet<String>, usize, bool, f64)> =
        HashMap::new();
    let mut jobs_by_id: HashMap<String, (std::collections::HashSet<String>, usize, bool, f64)> =
        HashMap::new();
    let mut discovered_titles: HashMap<String, (String, String, f64)> = HashMap::new();

    if let Ok(conn) = rt.db.open() {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT j.id, j.options_json, j.status, COALESCE(j.updated_at, j.created_at, 0.0),
                    EXISTS(SELECT 1 FROM images i WHERE i.job_id = j.id AND i.output_path IS NOT NULL)
             FROM jobs j
             WHERE j.status NOT IN ('CANCELLED')",
        ) {
            if let Ok(iter) = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f64>(3)?,
                    r.get::<_, i64>(4)? > 0,
                ))
            }) {
                for (_, opts_raw, status, updated_at, has_img) in iter.flatten() {
                    let opts: Value = serde_json::from_str(&opts_raw).unwrap_or_else(|_| json!({}));
                    let ch_slug = folder_slug(&extract_job_chapter(&opts), "1");
                    let jtitle = extract_job_title(&opts);
                    let jslug = extract_job_title_slug(&opts);
                    let skey = slug_match_key(&jslug);
                    let cover_ok = has_img && matches!(status.as_str(), "COMPLETED" | "REVIEW");
                    if !skey.is_empty() {
                        let e = jobs_by_key
                            .entry(skey.clone())
                            .or_insert_with(|| (Default::default(), 0, false, 0.0));
                        e.0.insert(ch_slug.clone());
                        e.1 += 1;
                        e.2 |= cover_ok;
                        e.3 = e.3.max(updated_at);
                        if !jtitle.eq_ignore_ascii_case("tanpa judul") && skey != "tanpajudul" {
                            let d = discovered_titles
                                .entry(skey)
                                .or_insert_with(|| (jtitle.clone(), jslug.clone(), updated_at));
                            if updated_at >= d.2 {
                                d.0 = jtitle;
                                d.1 = jslug;
                                d.2 = updated_at;
                            }
                        }
                    }
                    if let Some(cid) = opts.get("comic_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        let e = jobs_by_id
                            .entry(cid.to_string())
                            .or_insert_with(|| (Default::default(), 0, false, 0.0));
                        e.0.insert(ch_slug);
                        e.1 += 1;
                        e.2 |= cover_ok;
                        e.3 = e.3.max(updated_at);
                    }
                }
            }
        }

        // Auto-register any worked comic title missing from `comics` (e.g. submitted via CLI/API)
        let mut existing_keys: std::collections::HashSet<String> = std::collections::HashSet::new();
        if let Ok(mut cstmt) = conn.prepare("SELECT slug FROM comics") {
            if let Ok(citer) = cstmt.query_map([], |r| r.get::<_, String>(0)) {
                for s in citer.flatten() {
                    existing_keys.insert(slug_match_key(&s));
                }
            }
        }
        for (skey, (title, slug, ts)) in discovered_titles {
            if !existing_keys.contains(&skey) {
                let _ = ensure_comic_book_for_job(&conn, &title, &slug, None, ts);
                existing_keys.insert(skey);
            }
        }
    }

    let comics = match rt.db.list_comics() {
        Ok(rows) => rows,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    let mut raw_lang_by_id: HashMap<String, String> = HashMap::new();
    if let Ok(settings) = rt.db.list_settings() {
        for s in settings {
            if let Some(cid) = s.key.strip_prefix("comic_raw_lang:") {
                let norm = comic_ocr::OcrLanguage::from_str_lossy(&s.value)
                    .as_str()
                    .to_string();
                raw_lang_by_id.insert(cid.to_string(), norm);
            }
        }
    }

    let mut enriched: Vec<(f64, Value)> = comics
        .into_iter()
        .map(|c| {
            let skey = slug_match_key(&c.slug);
            let mut ch_set: std::collections::HashSet<String> = Default::default();
            let mut jcnt = c.job_count.max(0) as usize;
            let mut has_cover = false;
            let mut latest_at = c.updated_at;
            if let Some((chs, jc, hc, ts)) = jobs_by_key.get(&skey) {
                ch_set.extend(chs.iter().cloned());
                jcnt = jcnt.max(*jc);
                has_cover |= *hc;
                latest_at = latest_at.max(*ts);
            }
            if let Some((chs, jc, hc, ts)) = jobs_by_id.get(&c.id) {
                ch_set.extend(chs.iter().cloned());
                jcnt = jcnt.max(*jc);
                has_cover |= *hc;
                latest_at = latest_at.max(*ts);
            }
            let ch_count = (c.chapter_count.max(0) as usize).max(ch_set.len());
            let raw_language = raw_lang_by_id
                .get(&c.id)
                .cloned()
                .unwrap_or_else(|| "auto".into());
            (
                latest_at,
                json!({
                    "id": c.id,
                    "title": c.title,
                    "slug": c.slug,
                    "category": c.category,
                    "raw_language": raw_language,
                    "created_at": c.created_at,
                    "updated_at": latest_at,
                    "chapter_count": ch_count,
                    "job_count": jcnt,
                    "has_cover": has_cover,
                }),
            )
        })
        .collect();

    enriched.sort_by(|a, b| b.0.total_cmp(&a.0));
    let out: Vec<Value> = enriched.into_iter().map(|(_, v)| v).collect();

    Json(out).into_response()
}

/// Serve a cached 3:4 portrait cover thumbnail (`360x480` JPEG) extracted from the first
/// non-gutter artwork region of the comic's latest completed page.
async fn get_comic_cover(
    State(rt): State<AppState>,
    AxumPath(comic_id): AxumPath<String>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let comic_slug: Option<String> = conn
        .query_row("SELECT slug FROM comics WHERE id=?", params![comic_id], |r| r.get(0))
        .optional()
        .unwrap_or(None);
    let Some(comic_slug) = comic_slug else {
        return api_err(StatusCode::NOT_FOUND, "Comic not found");
    };
    let target_key = slug_match_key(&comic_slug);

    // Find latest completed/review job for this comic that has an existing rendered page image
    let mut source_img_path: Option<PathBuf> = None;
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id, options_json FROM jobs WHERE status IN ('COMPLETED','REVIEW') ORDER BY COALESCE(completed_at, updated_at) DESC",
    ) {
        if let Ok(iter) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (jid, opts_raw) in iter.flatten() {
                let opts: Value = serde_json::from_str(&opts_raw).unwrap_or_else(|_| json!({}));
                let jcid = opts.get("comic_id").and_then(|v| v.as_str()).unwrap_or("");
                let jkey = slug_match_key(&extract_job_title_slug(&opts));
                if jcid == comic_id || jkey == target_key {
                    if let Ok(imgs) = rt.db.list_images_for_job(&jid) {
                        for img in imgs {
                            if let Some(p) = img.output_path {
                                let pb = PathBuf::from(&p);
                                if pb.is_file() {
                                    source_img_path = Some(pb);
                                    break;
                                }
                            }
                        }
                    }
                    if source_img_path.is_some() {
                        break;
                    }
                }
            }
        }
    }

    let Some(src_path) = source_img_path else {
        return api_err(StatusCode::NOT_FOUND, "No cover available yet");
    };

    let cache_dir = rt.cfg.jobs_dir.join("library").join(&comic_slug);
    let _ = std::fs::create_dir_all(&cache_dir);
    let cache_path = cache_dir.join("cover@360.jpg");

    let needs_gen = match (std::fs::metadata(&cache_path), std::fs::metadata(&src_path)) {
        (Ok(cm), Ok(sm)) => {
            cm.len() < 1024
                || sm
                    .modified()
                    .ok()
                    .zip(cm.modified().ok())
                    .is_some_and(|(s, c)| s > c)
        }
        _ => true,
    };

    if needs_gen {
        let src_clone = src_path.clone();
        let cache_clone = cache_path.clone();
        let res = tokio::task::spawn_blocking(move || generate_book_cover_jpeg(&src_clone, &cache_clone)).await;
        if !matches!(res, Ok(Ok(()))) {
            return api_err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to render cover");
        }
    }

    match tokio::fs::read(&cache_path).await {
        Ok(bytes) => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, "image/jpeg".parse().unwrap());
            headers.insert(
                header::CACHE_CONTROL,
                "public, max-age=300".parse().unwrap(),
            );
            (headers, Body::from(bytes)).into_response()
        }
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// Crop a vibrant 3:4 portrait thumbnail (`360x480`) from a webtoon strip, skipping top
/// uniform white/black gutters or dark intro banners so the book cover showcases real artwork.
fn generate_book_cover_jpeg(src: &Path, dst: &Path) -> Result<()> {
    use image::imageops::{self, FilterType};
    let img = image::open(src)?.to_rgb8();
    let (w, h) = img.dimensions();
    if w < 16 || h < 16 {
        anyhow::bail!("image too small");
    }
    let crop_h = ((w as f32 * 4.0 / 3.0).round() as u32).min(h);
    // Scan downward in 24px steps (up to 45% of strip) for the first non-uniform colorful/detailed artwork band
    let max_scan = h.saturating_sub(crop_h).min((h as f32 * 0.45) as u32);
    let mut best_y = 0u32;
    let mut y = 0u32;
    while y <= max_scan {
        let mut lumas = Vec::new();
        let mut sat_sum = 0u64;
        for sy in (y..(y + 120).min(h)).step_by(12) {
            for sx in (0..w).step_by(16) {
                let p = img.get_pixel(sx, sy);
                let l = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
                lumas.push(l);
                sat_sum += (p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])) as u64;
            }
        }
        if !lumas.is_empty() {
            let mean = lumas.iter().sum::<f32>() / lumas.len() as f32;
            let std = (lumas.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / lumas.len() as f32).sqrt();
            let avg_sat = sat_sum as f32 / lumas.len() as f32;
            // Skip pure white gutter (mean > 240, std < 18) and dark solid intro banners (mean < 28, std < 22)
            let is_gutter_or_banner = (mean > 236.0 && std < 22.0) || (mean < 32.0 && std < 26.0);
            if !is_gutter_or_banner && (std >= 24.0 || avg_sat >= 16.0) {
                best_y = y;
                break;
            }
        }
        y += 36;
    }

    let cropped = imageops::crop_imm(&img, 0, best_y, w, crop_h).to_image();
    let resized = imageops::resize(&cropped, 360, 480, FilterType::Triangle);
    let mut buf = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 86);
    enc.encode(
        resized.as_raw(),
        resized.width(),
        resized.height(),
        image::ExtendedColorType::Rgb8,
    )?;
    std::fs::write(dst, buf)?;
    Ok(())
}

#[derive(Deserialize)]
struct ComicTitleBody {
    title: Option<String>,
    category: Option<String>,
    #[serde(alias = "rawLanguage", alias = "source_language", alias = "sourceLanguage")]
    raw_language: Option<String>,
}

async fn post_comic(State(rt): State<AppState>, Json(body): Json<ComicTitleBody>) -> Response {
    let title: String = body
        .title
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(120)
        .collect();
    if title.is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "Comic title is required");
    }
    let category = body
        .category
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "manhwa".into());
    let raw_language = body
        .raw_language
        .as_deref()
        .map(comic_ocr::OcrLanguage::from_str_lossy)
        .map(|l| l.as_str().to_string())
        .unwrap_or_else(|| "auto".into());
    let slug = folder_slug(&title, "comic");
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let exists: Option<String> = conn
        .query_row("SELECT id FROM comics WHERE slug=?", params![slug], |r| r.get(0))
        .optional()
        .unwrap_or(None);
    if exists.is_some() {
        return api_err(StatusCode::CONFLICT, "Comic folder already exists");
    }
    let id = Uuid::new_v4().to_string();
    let now = now_unix_f64();
    if let Err(e) = conn.execute(
        "INSERT INTO comics(id, title, slug, category, created_at, updated_at) VALUES(?,?,?,?,?,?)",
        params![id, title, slug, category, now, now],
    ) {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    if raw_language != "auto" {
        let _ = rt.db.set_setting(&format!("comic_raw_lang:{id}"), &raw_language);
    }
    let _ = std::fs::create_dir_all(rt.cfg.jobs_dir.join("library").join(&slug));
    let _ = std::fs::create_dir_all(&rt.cfg.memory_dir);
    // Prevent a brand-new comic book from inheriting stale/orphaned memory files left behind
    // by previously deleted comics (unless there are already active/completed jobs for this slug).
    let has_existing_jobs: bool = conn
        .prepare("SELECT options_json FROM jobs WHERE status NOT IN ('CANCELLED')")
        .ok()
        .and_then(|mut s| {
            let target = slug_match_key(&slug);
            let matched = s
                .query_map([], |r| r.get::<_, String>(0))
                .ok()?
                .flatten()
                .any(|raw| {
                    serde_json::from_str::<Value>(&raw)
                        .ok()
                        .is_some_and(|opts| slug_match_key(&extract_job_title_slug(&opts)) == target)
                });
            Some(matched)
        })
        .unwrap_or(false);
    if !has_existing_jobs {
        let _ = std::fs::remove_file(rt.cfg.memory_dir.join(format!("{slug}.json")));
        let _ = std::fs::remove_dir_all(rt.cfg.memory_dir.join(&slug));
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "title": title,
            "slug": slug,
            "category": category,
            "raw_language": raw_language,
            "created_at": now,
            "updated_at": now,
        })),
    )
        .into_response()
}

async fn patch_comic(
    State(rt): State<AppState>,
    AxumPath(comic_id): AxumPath<String>,
    Json(body): Json<ComicTitleBody>,
) -> Response {
    let new_title_opt: Option<String> = body.title.map(|raw| {
        raw.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(120)
            .collect()
    });
    let new_lang_opt: Option<String> = body.raw_language.as_deref().map(|raw| {
        comic_ocr::OcrLanguage::from_str_lossy(raw)
            .as_str()
            .to_string()
    });
    let wants_rename = new_title_opt.as_ref().is_some_and(|t| !t.is_empty());
    if !wants_rename && new_lang_opt.is_none() {
        return api_err(
            StatusCode::BAD_REQUEST,
            "Comic title or raw_language is required",
        );
    }
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let existing: Option<(String, String)> = conn
        .query_row(
            "SELECT title, slug FROM comics WHERE id=?",
            params![comic_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((mut final_title, mut final_slug)) = existing else {
        return api_err(StatusCode::NOT_FOUND, "Comic folder not found");
    };
    let now = now_unix_f64();

    if let Some(title) = new_title_opt.filter(|t| !t.is_empty()) {
        let slug = folder_slug(&title, "comic");
        if title != final_title || slug != final_slug {
            let active: i64 = conn
                .query_row(
                    "SELECT count(*) FROM jobs WHERE json_extract(options_json,'$.comic_id')=? AND status IN ('QUEUED','WAITING_RESOURCE','PROCESSING')",
                    params![comic_id],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            if active > 0 {
                return api_err(
                    StatusCode::CONFLICT,
                    "Tunggu proses chapter selesai sebelum mengganti nama komik.",
                );
            }
            let old_dir = rt.cfg.jobs_dir.join("library").join(&final_slug);
            let new_dir = rt.cfg.jobs_dir.join("library").join(&slug);
            if final_slug != slug && old_dir.exists() && !new_dir.exists() {
                let _ = std::fs::rename(&old_dir, &new_dir);
            }
            let _ = conn.execute(
                "UPDATE comics SET title=?, slug=?, updated_at=? WHERE id=?",
                params![title, slug, now, comic_id],
            );
            final_title = title;
            final_slug = slug;
        }
    }

    let raw_language = if let Some(lang) = new_lang_opt {
        if let Err(e) = rt.db.set_setting(&format!("comic_raw_lang:{comic_id}"), &lang) {
            return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        let _ = conn.execute(
            "UPDATE comics SET updated_at=? WHERE id=?",
            params![now, comic_id],
        );
        lang
    } else {
        let saved = rt
            .db
            .get_setting(&format!("comic_raw_lang:{comic_id}"), "auto")
            .unwrap_or_else(|_| "auto".into());
        comic_ocr::OcrLanguage::from_str_lossy(&saved)
            .as_str()
            .to_string()
    };

    Json(json!({
        "id": comic_id,
        "title": final_title,
        "slug": final_slug,
        "raw_language": raw_language,
        "updated_at": now,
    }))
    .into_response()
}

async fn get_comic_deletion_preview(
    State(rt): State<AppState>,
    AxumPath(comic_id): AxumPath<String>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let comic: Option<(String, String)> = conn
        .query_row(
            "SELECT title, slug FROM comics WHERE id=?",
            params![comic_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((title, slug)) = comic else {
        return api_err(StatusCode::NOT_FOUND, "Comic not found");
    };
    let chapter_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM chapters WHERE comic_id=?",
            params![comic_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let job_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM jobs WHERE json_extract(options_json,'$.comic_id')=?",
            params![comic_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let has_running: i64 = conn
        .query_row(
            "SELECT count(*) FROM jobs WHERE json_extract(options_json,'$.comic_id')=? AND status='PROCESSING'",
            params![comic_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let dir = rt.cfg.jobs_dir.join("library").join(&slug);
    Json(json!({
        "id": comic_id,
        "title": title,
        "chapter_count": chapter_count,
        "job_count": job_count,
        "bytes": dir_size_bytes(&dir),
        "has_running_job": has_running > 0,
    }))
    .into_response()
}

async fn delete_comic(
    State(rt): State<AppState>,
    AxumPath(comic_id): AxumPath<String>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let slug: Option<String> = conn
        .query_row("SELECT slug FROM comics WHERE id=?", params![comic_id], |r| {
            r.get(0)
        })
        .optional()
        .unwrap_or(None);
    let Some(slug) = slug else {
        return api_err(StatusCode::NOT_FOUND, "Comic not found");
    };
    let has_running: i64 = conn
        .query_row(
            "SELECT count(*) FROM jobs WHERE json_extract(options_json,'$.comic_id')=? AND status='PROCESSING'",
            params![comic_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if has_running > 0 {
        return api_err(
            StatusCode::CONFLICT,
            "A comic with a processing job cannot be deleted",
        );
    }
    let _ = conn.execute(
        "DELETE FROM jobs WHERE json_extract(options_json,'$.comic_id')=?",
        params![comic_id],
    );
    let _ = conn.execute("DELETE FROM comics WHERE id=?", params![comic_id]);
    let _ = conn.execute(
        "DELETE FROM settings WHERE key IN (?, ?)",
        params![
            format!("comic_raw_lang:{comic_id}"),
            format!("comic_raw_link:{comic_id}")
        ],
    );
    let dir = rt.cfg.jobs_dir.join("library").join(&slug);
    let bytes = dir_size_bytes(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    Json(json!({ "id": comic_id, "status": "DELETED", "bytes": bytes })).into_response()
}

async fn get_comic_chapters(
    State(rt): State<AppState>,
    AxumPath(comic_id): AxumPath<String>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let comic_info: Option<(String, String)> = conn
        .query_row(
            "SELECT title, slug FROM comics WHERE id=?",
            params![comic_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap_or(None);
    let (comic_title, comic_slug) = comic_info.unwrap_or_default();

    let mut stmt = match conn.prepare(
        "SELECT ch.id, ch.comic_id, ch.number, ch.slug, ch.created_at, ch.updated_at, count(j.id) job_count
         FROM chapters ch
         LEFT JOIN jobs j ON json_extract(j.options_json,'$.chapter_id') = ch.id
         WHERE ch.comic_id = ?
         GROUP BY ch.id
         ORDER BY CAST(ch.number AS REAL), ch.created_at",
    ) {
        Ok(s) => s,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let mut rows: Vec<Value> = stmt
        .query_map(params![comic_id], |r| {
            let num: String = r.get(2)?;
            let slug: String = r.get(3)?;
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "comic_id": r.get::<_, String>(1)?,
                "number": num,
                "slug": slug,
                "title": comic_title,
                "title_slug": comic_slug,
                "created_at": r.get::<_, f64>(4)?,
                "updated_at": r.get::<_, f64>(5)?,
                "job_count": r.get::<_, i64>(6)?,
            }))
        })
        .map(|it| it.filter_map(|x| x.ok()).collect())
        .unwrap_or_default();

    // Enrich with merged page counts + discover chapters present in jobs by comic_id or normalized title_slug
    if !comic_slug.is_empty() {
        let comic_match = slug_match_key(&comic_slug);
        // ch_slug -> (display_num, job_count, page_count, latest_job_id, latest_status, latest_ts)
        let mut by_ch_slug: std::collections::BTreeMap<
            String,
            (String, usize, usize, Option<String>, String, f64),
        > = std::collections::BTreeMap::new();
        if let Ok(mut jstmt) = conn.prepare(
            "SELECT id, options_json, status, COALESCE(updated_at, created_at, 0.0)
             FROM jobs
             WHERE status NOT IN ('CANCELLED')
             ORDER BY created_at ASC",
        ) {
            if let Ok(iter) = jstmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, f64>(3)?,
                ))
            }) {
                for (jid, opts_str, status, ts) in iter.flatten() {
                    let opts: Value = serde_json::from_str(&opts_str).unwrap_or_else(|_| json!({}));
                    let jslug = extract_job_title_slug(&opts);
                    let jcid = opts.get("comic_id").and_then(|v| v.as_str()).unwrap_or("");
                    if jcid == comic_id || slug_match_key(&jslug) == comic_match {
                        let ch_num = extract_job_chapter(&opts);
                        let ch_slug = folder_slug(&ch_num, "1");
                        let entry = by_ch_slug.entry(ch_slug).or_insert_with(|| {
                            (ch_num, 0, 0, None, String::new(), 0.0)
                        });
                        entry.1 += 1;
                        if ts >= entry.5 {
                            entry.3 = Some(jid);
                            entry.4 = status;
                            entry.5 = ts;
                        }
                    }
                }
            }
        }
        // Fill merged page_count for each discovered chapter
        for entry in by_ch_slug.values_mut() {
            if let Ok(merged) = collect_merged_chapter_images(&rt, &comic_slug, &entry.0) {
                entry.2 = merged.images.len();
            }
        }

        let mut seen_slugs = std::collections::HashSet::new();
        for row in &mut rows {
            if let Some(s) = row.get("slug").and_then(|v| v.as_str()).map(|s| s.to_string()) {
                seen_slugs.insert(s.clone());
                if let Some((_, jcnt, pcnt, latest_jid, latest_st, latest_ts)) = by_ch_slug.get(&s) {
                    let existing = row.get("job_count").and_then(|v| v.as_i64()).unwrap_or(0);
                    row["job_count"] = json!(existing.max(*jcnt as i64));
                    row["page_count"] = json!(*pcnt);
                    row["latest_job_id"] = json!(latest_jid);
                    row["latest_status"] = json!(latest_st);
                    let existing_ts = row.get("updated_at").and_then(|v| v.as_f64()).unwrap_or(0.0);
                    if *latest_ts > existing_ts {
                        row["updated_at"] = json!(*latest_ts);
                    }
                } else {
                    row["page_count"] = json!(0);
                    row["latest_job_id"] = Value::Null;
                    row["latest_status"] = json!("EMPTY");
                }
            }
        }
        for (ch_slug, (ch_num, jcnt, pcnt, latest_jid, latest_st, latest_ts)) in by_ch_slug {
            if !seen_slugs.contains(&ch_slug) {
                rows.push(json!({
                    "id": format!("virtual:{comic_slug}:{ch_slug}"),
                    "comic_id": comic_id,
                    "number": ch_num,
                    "slug": ch_slug,
                    "title": comic_title,
                    "title_slug": comic_slug,
                    "created_at": latest_ts,
                    "updated_at": latest_ts,
                    "job_count": jcnt,
                    "page_count": pcnt,
                    "latest_job_id": latest_jid,
                    "latest_status": latest_st,
                }));
            }
        }
    }

    rows.sort_by(|a, b| {
        let sa = a.get("number").and_then(|v| v.as_str()).unwrap_or("");
        let sb = b.get("number").and_then(|v| v.as_str()).unwrap_or("");
        natural_sort_key(sb).cmp(&natural_sort_key(sa))
    });

    Json(rows).into_response()
}

#[derive(Deserialize)]
struct MergedChapterQuery {
    job_id: Option<String>,
    title_slug: Option<String>,
    title: Option<String>,
    chapter: Option<String>,
}

struct MergedChapterData {
    title: String,
    title_slug: String,
    chapter: String,
    job_ids: Vec<String>,
    images: Vec<ImageRow>,
}

fn extract_job_title(opts: &Value) -> String {
    opts.get("comic_title")
        .or_else(|| opts.get("title"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Tanpa Judul".into())
}

fn extract_job_title_slug(opts: &Value) -> String {
    if let Some(s) = opts
        .get("title_slug")
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return folder_slug(s, "komik");
    }
    folder_slug(&extract_job_title(opts), "komik")
}

fn extract_job_chapter(opts: &Value) -> String {
    opts.get("chapter")
        .or_else(|| opts.get("chapter_number"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "1".into())
}

/// Strip single upload batch prefix like `001_005.png` -> `005.png` so split 4-page jobs
/// merge and sort naturally by true page number (and re-runs deduplicate cleanly).
fn canonical_page_key(filename: &str) -> String {
    let lower = filename.trim().to_ascii_lowercase();
    if let Some((prefix, rest)) = lower.split_once('_') {
        if !prefix.is_empty() && prefix.chars().all(|c| c.is_ascii_digit()) && !rest.is_empty() {
            return rest.to_string();
        }
    }
    lower
}

/// Split a filename into alternating non-digit / numeric tokens for natural sort (`002` < `010`).
fn natural_sort_key(s: &str) -> Vec<(u8, u64, String)> {
    let mut out = Vec::new();
    let mut chars = s.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_ascii_digit() {
            let mut num_s = String::new();
            while let Some(&d) = chars.peek() {
                if d.is_ascii_digit() {
                    num_s.push(d);
                    chars.next();
                } else {
                    break;
                }
            }
            let n = num_s.parse::<u64>().unwrap_or(0);
            out.push((0, n, num_s));
        } else {
            let mut txt = String::new();
            while let Some(&ch) = chars.peek() {
                if !ch.is_ascii_digit() {
                    txt.push(ch);
                    chars.next();
                } else {
                    break;
                }
            }
            out.push((1, 0, txt));
        }
    }
    out
}

fn collect_merged_chapter_images(
    rt: &AppState,
    title_slug_raw: &str,
    chapter_raw: &str,
) -> Result<MergedChapterData> {
    let target_slug = folder_slug(title_slug_raw, "komik");
    let target_match = slug_match_key(&target_slug);
    let target_ch_slug = folder_slug(chapter_raw, "1");
    let conn = rt.db.open()?;
    let mut stmt = conn.prepare(
        "SELECT id, options_json, created_at
         FROM jobs
         WHERE status IN ('COMPLETED', 'REVIEW')
         ORDER BY created_at ASC",
    )?;
    let mut matching_jobs: Vec<(String, Value, f64)> = Vec::new();
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
        ))
    })?;
    for row in rows.flatten() {
        let opts: Value = serde_json::from_str(&row.1).unwrap_or_else(|_| json!({}));
        let slug = extract_job_title_slug(&opts);
        let ch_slug = folder_slug(&extract_job_chapter(&opts), "1");
        if slug_match_key(&slug) == target_match && ch_slug == target_ch_slug {
            matching_jobs.push((row.0, opts, row.2));
        }
    }

    let mut jobs_with_images: Vec<(String, Value, Vec<ImageRow>)> = Vec::new();
    for (jid, opts, _) in matching_jobs {
        let imgs = rt.db.list_images_for_job(&jid)?;
        if !imgs.is_empty() {
            jobs_with_images.push((jid, opts, imgs));
        }
    }

    // If the latest completed job is a full-chapter re-run (`joined` mode or >= 8 rendered/input
    // pages), treat it as the authoritative chapter instead of concatenating older runs whose
    // filenames differ (e.g. `001.jpg` / `split_000.webp` vs `joined-001.png`).
    // Legacy small split batches (<= 7 pages per job, e.g. 4-page chunks) still merge together.
    let selected_jobs: Vec<(String, Value, Vec<ImageRow>)> = if let Some(last) = jobs_with_images.last() {
        let is_joined = last
            .1
            .get("raw_input_mode")
            .and_then(|v| v.as_str())
            .is_some_and(|m| m.eq_ignore_ascii_case("joined"))
            || last.2.iter().all(|im| im.filename.starts_with("joined-"));
        let input_count = last
            .1
            .get("input_files")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        if is_joined || last.2.len() >= 8 || input_count >= 8 {
            vec![jobs_with_images.pop().unwrap()]
        } else {
            jobs_with_images
        }
    } else {
        Vec::new()
    };

    let mut display_title = title_slug_raw.to_string();
    let mut display_ch = chapter_raw.to_string();
    let mut job_ids = Vec::new();
    // Deduplicate by canonical page key; iterating created_at ASC means newer re-runs overwrite older ones
    let mut dedup: HashMap<String, ImageRow> = HashMap::new();

    for (jid, opts, imgs) in selected_jobs {
        display_title = extract_job_title(&opts);
        display_ch = extract_job_chapter(&opts);
        job_ids.push(jid);
        for img in imgs {
            let key = canonical_page_key(&img.filename);
            dedup.insert(key, img);
        }
    }

    let mut keyed: Vec<(String, ImageRow)> = dedup.into_iter().collect();
    keyed.sort_by(|a, b| natural_sort_key(&a.0).cmp(&natural_sort_key(&b.0)));
    let images: Vec<ImageRow> = keyed.into_iter().map(|(_, img)| img).collect();

    Ok(MergedChapterData {
        title: display_title,
        title_slug: target_slug,
        chapter: display_ch,
        job_ids,
        images,
    })
}

fn resolve_merged_query(rt: &AppState, q: &MergedChapterQuery) -> Result<(String, String), Response> {
    if let Some(ref jid) = q.job_id {
        if !jid.trim().is_empty() {
            let job = match rt.db.get_job(jid.trim()) {
                Ok(Some(j)) => j,
                Ok(None) => return Err(api_err(StatusCode::NOT_FOUND, "Job not found")),
                Err(e) => return Err(api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
            };
            return Ok((
                extract_job_title_slug(&job.options),
                extract_job_chapter(&job.options),
            ));
        }
    }
    let slug = q
        .title_slug
        .as_deref()
        .or(q.title.as_deref())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| api_err(StatusCode::BAD_REQUEST, "job_id or title_slug is required"))?;
    let ch = q
        .chapter
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("1");
    Ok((folder_slug(slug, "komik"), ch.to_string()))
}

async fn get_merged_chapter_images(
    State(rt): State<AppState>,
    Query(q): Query<MergedChapterQuery>,
) -> Response {
    let (slug, ch) = match resolve_merged_query(&rt, &q) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match collect_merged_chapter_images(&rt, &slug, &ch) {
        Ok(data) => Json(json!({
            "title": data.title,
            "title_slug": data.title_slug,
            "chapter": data.chapter,
            "job_ids": data.job_ids,
            "page_count": data.images.len(),
            "images": data.images,
        }))
        .into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn get_merged_chapter_download(
    State(rt): State<AppState>,
    Query(q): Query<MergedChapterQuery>,
) -> Response {
    let (slug, ch) = match resolve_merged_query(&rt, &q) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let data = match collect_merged_chapter_images(&rt, &slug, &ch) {
        Ok(d) => d,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if data.images.is_empty() {
        return api_err(StatusCode::NOT_FOUND, "No rendered pages found for chapter");
    }

    let mut page_paths = Vec::with_capacity(data.images.len());
    let mut crops: HashMap<String, PageCrop> = HashMap::new();
    for img in &data.images {
        let Some(ref op) = img.output_path else {
            continue;
        };
        let p = PathBuf::from(op);
        if p.is_file() {
            if img.crop_top > 0 || img.crop_bottom > 0 {
                if let Some(fname) = p.file_name().and_then(|n| n.to_str()) {
                    crops.insert(
                        fname.to_string(),
                        PageCrop {
                            crop_top: img.crop_top.max(0) as u32,
                            crop_bottom: img.crop_bottom.max(0) as u32,
                        },
                    );
                }
            }
            page_paths.push(p);
        }
    }
    if page_paths.is_empty() {
        return api_err(StatusCode::NOT_FOUND, "Rendered page files missing on disk");
    }

    let ch_slug = folder_slug(&data.chapter, "1");
    let zip_dir = rt.cfg.jobs_dir.join("merged-exports");
    let _ = std::fs::create_dir_all(&zip_dir);
    let zip_path = zip_dir.join(format!("{}-ch-{}-{}.zip", data.title_slug, ch_slug, Uuid::new_v4()));
    if let Err(e) = build_chapter_webp_archive(&page_paths, &crops, &zip_path) {
        let _ = std::fs::remove_file(&zip_path);
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let bytes = match tokio::fs::read(&zip_path).await {
        Ok(b) => b,
        Err(e) => {
            let _ = std::fs::remove_file(&zip_path);
            return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
    };
    let _ = std::fs::remove_file(&zip_path);

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, "application/zip".parse().unwrap());
    headers.insert(
        header::CONTENT_DISPOSITION,
        format!(
            "attachment; filename=\"{}-ch-{}-full.zip\"",
            data.title_slug, ch_slug
        )
        .parse()
        .unwrap(),
    );
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    (headers, Body::from(bytes)).into_response()
}

#[derive(Deserialize)]
struct ChapterBody {
    number: Option<String>,
}

async fn post_comic_chapter(
    State(rt): State<AppState>,
    AxumPath(comic_id): AxumPath<String>,
    Json(body): Json<ChapterBody>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let comic_slug: Option<String> = conn
        .query_row("SELECT slug FROM comics WHERE id=?", params![comic_id], |r| {
            r.get(0)
        })
        .optional()
        .unwrap_or(None);
    let Some(comic_slug) = comic_slug else {
        return api_err(StatusCode::NOT_FOUND, "Comic folder not found");
    };
    let raw_num = body.number.unwrap_or_default();
    let number = raw_num
        .trim()
        .trim_start_matches("chapter")
        .trim_start_matches("Chapter")
        .trim()
        .chars()
        .take(40)
        .collect::<String>();
    if number.is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "Chapter number is required");
    }
    let slug = folder_slug(&number, "1");
    let exists: Option<String> = conn
        .query_row(
            "SELECT id FROM chapters WHERE comic_id=? AND slug=?",
            params![comic_id, slug],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None);
    if exists.is_some() {
        return api_err(StatusCode::CONFLICT, "Chapter folder already exists");
    }
    let id = Uuid::new_v4().to_string();
    let now = now_unix_f64();
    if let Err(e) = conn.execute(
        "INSERT INTO chapters(id, comic_id, number, slug, created_at, updated_at) VALUES(?,?,?,?,?,?)",
        params![id, comic_id, number, slug, now, now],
    ) {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let _ = conn.execute(
        "UPDATE comics SET updated_at=? WHERE id=?",
        params![now, comic_id],
    );
    let _ = std::fs::create_dir_all(
        rt.cfg
            .jobs_dir
            .join("library")
            .join(&comic_slug)
            .join(format!("chapter-{slug}")),
    );
    (
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "comic_id": comic_id,
            "number": number,
            "slug": slug,
            "created_at": now,
            "updated_at": now,
        })),
    )
        .into_response()
}

async fn get_chapter_preview(
    State(rt): State<AppState>,
    AxumPath(chapter_id): AxumPath<String>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let row: Option<(String, String, String, String, String)> = conn
        .query_row(
            "SELECT ch.number, ch.slug, c.title, c.slug, ch.comic_id
             FROM chapters ch JOIN comics c ON c.id = ch.comic_id WHERE ch.id=?",
            params![chapter_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((number, ch_slug, comic_title, comic_slug, _)) = row else {
        return api_err(StatusCode::NOT_FOUND, "Chapter not found");
    };
    let dir = rt
        .cfg
        .jobs_dir
        .join("library")
        .join(&comic_slug)
        .join(format!("chapter-{ch_slug}"));
    let job_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM jobs WHERE json_extract(options_json,'$.chapter_id')=?",
            params![chapter_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let running: i64 = conn
        .query_row(
            "SELECT count(*) FROM jobs WHERE json_extract(options_json,'$.chapter_id')=? AND status='PROCESSING'",
            params![chapter_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    Json(json!({
        "id": chapter_id,
        "number": number,
        "comic_title": comic_title,
        "job_count": job_count,
        "bytes": dir_size_bytes(&dir),
        "has_running_job": running > 0,
    }))
    .into_response()
}

async fn delete_chapter(
    State(rt): State<AppState>,
    AxumPath(chapter_id): AxumPath<String>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT ch.slug, c.slug FROM chapters ch JOIN comics c ON c.id=ch.comic_id WHERE ch.id=?",
            params![chapter_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((ch_slug, comic_slug)) = row else {
        return api_err(StatusCode::NOT_FOUND, "Chapter not found");
    };
    let running: i64 = conn
        .query_row(
            "SELECT count(*) FROM jobs WHERE json_extract(options_json,'$.chapter_id')=? AND status='PROCESSING'",
            params![chapter_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if running > 0 {
        return api_err(
            StatusCode::CONFLICT,
            "A chapter with a processing job cannot be deleted",
        );
    }
    let _ = conn.execute(
        "DELETE FROM jobs WHERE json_extract(options_json,'$.chapter_id')=?",
        params![chapter_id],
    );
    let _ = conn.execute("DELETE FROM chapters WHERE id=?", params![chapter_id]);
    let dir = rt
        .cfg
        .jobs_dir
        .join("library")
        .join(&comic_slug)
        .join(format!("chapter-{ch_slug}"));
    let bytes = dir_size_bytes(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    Json(json!({ "id": chapter_id, "status": "DELETED", "bytes": bytes })).into_response()
}

async fn get_comic_memory(
    State(rt): State<AppState>,
    AxumPath(comic_id): AxumPath<String>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let comic: Option<(String, String)> = conn
        .query_row(
            "SELECT title, slug FROM comics WHERE id=?",
            params![comic_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((title, slug)) = comic else {
        return api_err(StatusCode::NOT_FOUND, "Comic folder not found");
    };
    let memory = ComicMemory::load_for_slug(&rt.cfg.memory_dir, &slug);

    let mut ref_stmt = conn
        .prepare("SELECT id, chapter_number, summary_json, created_at FROM memory_references WHERE comic_id=? ORDER BY created_at DESC")
        .unwrap();
    let references: Vec<Value> = ref_stmt
        .query_map(params![comic_id], |r| {
            let sum_s: String = r.get(2)?;
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "chapter_number": r.get::<_, String>(1)?,
                "summary": serde_json::from_str::<Value>(&sum_s).unwrap_or_else(|_| json!({})),
                "created_at": r.get::<_, f64>(3)?,
            }))
        })
        .map(|it| it.filter_map(|x| x.ok()).collect())
        .unwrap_or_default();

    Json(json!({
        "comic": { "id": comic_id, "title": title, "slug": slug },
        "memory": memory,
        "profile": memory,
        "references": references,
        "jobs": [],
    }))
    .into_response()
}

async fn put_comic_memory(
    State(rt): State<AppState>,
    AxumPath(comic_id): AxumPath<String>,
    Json(body): Json<ComicMemory>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let comic: Option<(String, String)> = conn
        .query_row(
            "SELECT title, slug FROM comics WHERE id=?",
            params![comic_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((title, slug)) = comic else {
        return api_err(StatusCode::NOT_FOUND, "Comic folder not found");
    };
    if let Err(e) = body.save_for_slug(&rt.cfg.memory_dir, &slug) {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let saved = ComicMemory::load_for_slug(&rt.cfg.memory_dir, &slug);
    Json(json!({
        "comic": { "id": comic_id, "title": title, "slug": slug },
        "memory": saved,
        "status": "SAVED",
    }))
    .into_response()
}

async fn get_slug_memory(
    State(rt): State<AppState>,
    AxumPath(raw_slug): AxumPath<String>,
) -> Response {
    let slug = folder_slug(&raw_slug, "komik");
    let memory = ComicMemory::load_for_slug(&rt.cfg.memory_dir, &slug);
    Json(json!({
        "slug": slug,
        "memory": memory,
    }))
    .into_response()
}

async fn put_slug_memory(
    State(rt): State<AppState>,
    AxumPath(raw_slug): AxumPath<String>,
    Json(body): Json<ComicMemory>,
) -> Response {
    let slug = folder_slug(&raw_slug, "komik");
    if let Err(e) = body.save_for_slug(&rt.cfg.memory_dir, &slug) {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let saved = ComicMemory::load_for_slug(&rt.cfg.memory_dir, &slug);
    Json(json!({
        "slug": slug,
        "memory": saved,
        "status": "SAVED",
    }))
    .into_response()
}

// ── Jobs & Queue ───────────────────────────────────────────────────────────

async fn get_queue(State(rt): State<AppState>) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let mut stmt = match conn.prepare(
        "SELECT id, status, stage, progress, options_json, queue_position, created_at
         FROM jobs
         WHERE status IN ('PROCESSING', 'QUEUED', 'WAITING_RESOURCE')
         ORDER BY CASE status WHEN 'PROCESSING' THEN 0 ELSE 1 END,
                  COALESCE(queue_position, created_at), created_at",
    ) {
        Ok(s) => s,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let rows: Vec<Value> = stmt
        .query_map([], |r| {
            let opts: String = r.get(4)?;
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "status": r.get::<_, String>(1)?,
                "stage": r.get::<_, String>(2)?,
                "progress": r.get::<_, f64>(3)?,
                "options": serde_json::from_str::<Value>(&opts).unwrap_or_else(|_| json!({})),
                "queue_position": r.get::<_, Option<f64>>(5)?,
                "created_at": r.get::<_, f64>(6)?,
            }))
        })
        .map(|it| it.filter_map(|x| x.ok()).collect())
        .unwrap_or_default();
    Json(rows).into_response()
}

#[derive(Deserialize)]
struct JobsQuery {
    limit: Option<usize>,
}

async fn get_jobs(State(rt): State<AppState>, Query(q): Query<JobsQuery>) -> Response {
    let limit = q.limit.unwrap_or(20).clamp(1, 100);
    match rt.db.list_jobs(limit) {
        Ok(jobs) => Json(jobs).into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn get_job(State(rt): State<AppState>, AxumPath(job_id): AxumPath<String>) -> Response {
    match rt.db.get_job(&job_id) {
        Ok(Some(job)) => Json(job).into_response(),
        Ok(None) => api_err(StatusCode::NOT_FOUND, "Job not found"),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn post_job(State(rt): State<AppState>, mut multipart: Multipart) -> Response {
    let mut fields: HashMap<String, String> = HashMap::new();
    let mut uploaded: Vec<(String, Vec<u8>)> = Vec::new();

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        if let Some(filename) = field.file_name().map(|s| s.to_string()) {
            let safe_name: String = Path::new(&filename)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "upload.png".into())
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' })
                .collect();
            match field.bytes().await {
                Ok(bytes) if !bytes.is_empty() => uploaded.push((safe_name, bytes.to_vec())),
                Ok(_) => return api_err(StatusCode::BAD_REQUEST, "Uploaded file is empty"),
                Err(e) => return api_err(StatusCode::BAD_REQUEST, format!("Upload error: {e}")),
            }
        } else if let Ok(val) = field.text().await {
            fields.insert(name, val);
        }
    }

    if uploaded.is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "At least one image or ZIP is required");
    }

    let mut title = fields
        .get("title")
        .or_else(|| fields.get("comic_title"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    if title.is_empty() {
        if let Some(cid) = fields.get("comic_id").map(|s| s.trim()).filter(|s| !s.is_empty()) {
            if let Ok(conn) = rt.db.open() {
                if let Ok(Some(db_title)) = conn
                    .query_row("SELECT title FROM comics WHERE id=?", params![cid], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()
                {
                    title = db_title;
                }
            }
        }
    }
    if title.is_empty() {
        title = "Tanpa Judul".into();
    }
    let chapter = fields
        .get("chapter")
        .or_else(|| fields.get("chapter_number"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "1".into());
    let title_slug = folder_slug(&title, "komik");
    let ch_slug = folder_slug(&chapter, "1");

    let job_uuid = Uuid::new_v4().to_string();
    let job_root = rt
        .cfg
        .jobs_dir
        .join("library")
        .join(&title_slug)
        .join(format!("chapter-{ch_slug}"))
        .join(&job_uuid);
    let original_dir = job_root.join("original");
    let output_dir = job_root.join("output");
    if let Err(e) = std::fs::create_dir_all(&original_dir).and_then(|_| std::fs::create_dir_all(&output_dir)) {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }

    let mut extracted_files: Vec<PathBuf> = Vec::new();
    let mut original_names: Vec<String> = Vec::new();
    let mut page_seq = 1usize;

    for (fname, bytes) in uploaded {
        original_names.push(fname.clone());
        let ext = Path::new(&fname)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext == "zip" {
            let cursor = std::io::Cursor::new(bytes);
            let Ok(mut archive) = zip::ZipArchive::new(cursor) else {
                let _ = std::fs::remove_dir_all(&job_root);
                return api_err(StatusCode::BAD_REQUEST, "Invalid ZIP archive");
            };
            let mut names: Vec<String> = (0..archive.len())
                .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_string()))
                .collect();
            names.sort();
            for entry_name in names {
                let Ok(mut entry) = archive.by_name(&entry_name) else {
                    continue;
                };
                if entry.is_dir() {
                    continue;
                }
                let inner_ext = Path::new(&entry_name)
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !SUPPORTED_INPUT_EXTS.contains(&inner_ext.as_str()) {
                    continue;
                }
                let mut buf = Vec::new();
                if entry.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                    let dest = original_dir.join(format!("{page_seq:03}.{inner_ext}"));
                    if std::fs::write(&dest, &buf).is_ok() {
                        extracted_files.push(dest);
                        page_seq += 1;
                    }
                }
            }
        } else if SUPPORTED_INPUT_EXTS.contains(&ext.as_str()) {
            let dest = original_dir.join(format!("{page_seq:03}_{fname}"));
            if let Err(e) = std::fs::write(&dest, &bytes) {
                let _ = std::fs::remove_dir_all(&job_root);
                return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
            extracted_files.push(dest);
            page_seq += 1;
        } else {
            let _ = std::fs::remove_dir_all(&job_root);
            return api_err(
                StatusCode::BAD_REQUEST,
                "Only PNG, JPEG, WebP, AVIF, and ZIP files are supported",
            );
        }
    }

    if extracted_files.is_empty() {
        let _ = std::fs::remove_dir_all(&job_root);
        return api_err(StatusCode::BAD_REQUEST, "No valid images found in upload");
    }

    let first_input = extracted_files[0].clone();
    let output_zip = output_dir.join("chapter-translated.zip");
    let clean_only = fields
        .get("cleanOnly")
        .or_else(|| fields.get("clean_only"))
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on"));

    let mut options = json!({
        "provider": fields.get("provider").cloned().unwrap_or_else(|| rt.cfg.default_provider.clone()),
        "comic_title": title,
        "title_slug": title_slug,
        "chapter": chapter,
        "pipeline_engine": "v5",
        "layout_engine": "v5",
        "hybrid_mode": "rust-lama-onnx",
        "raw_input_mode": fields.get("rawMode").or_else(|| fields.get("raw_input_mode")).cloned().unwrap_or_else(|| "original".into()),
        "clean_only": clean_only,
        "min_y": fields.get("minY").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0),
        "crop_top": fields.get("cropTop").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0),
        "crop_bottom": fields.get("cropBottom").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0),
        "original_filename": if original_names.len() == 1 { original_names[0].clone() } else { format!("{} images", original_names.len()) },
        "original_names": original_names,
        "input_files": extracted_files.iter().filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string())).collect::<Vec<_>>(),
    });
    if let Some(raw_lang) = fields
        .get("sourceLanguage")
        .or_else(|| fields.get("source_language"))
        .or_else(|| fields.get("rawLanguage"))
        .or_else(|| fields.get("raw_language"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        options["source_language"] = json!(comic_ocr::OcrLanguage::from_str_lossy(raw_lang).as_str());
    }
    let explicit_cid = fields
        .get("comicId")
        .or_else(|| fields.get("comic_id"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    if let Ok(conn) = rt.db.open() {
        if let Some(resolved_cid) =
            ensure_comic_book_for_job(&conn, &title, &title_slug, explicit_cid, now_unix_f64())
        {
            options["comic_id"] = json!(resolved_cid);
        }
    } else if let Some(cid) = explicit_cid {
        options["comic_id"] = json!(cid);
    }
    if let Some(chid) = fields.get("chapterId").filter(|s| !s.is_empty()) {
        options["chapter_id"] = json!(chid);
    }

    match rt.db.enqueue_job(&first_input, &output_zip, Some(&output_zip), &options) {
        Ok(job) => (StatusCode::CREATED, Json(job)).into_response(),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&job_root);
            api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
        }
    }
}

async fn post_cancel_job(
    State(rt): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
) -> Response {
    match rt.db.cancel_job(&job_id) {
        Ok(true) => Json(json!({ "id": job_id, "status": "CANCELLED" })).into_response(),
        Ok(false) => api_err(
            StatusCode::CONFLICT,
            "Job is missing or can no longer be stopped",
        ),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct QueueMoveBody {
    move_: Option<String>,
    #[serde(rename = "move")]
    mv: Option<String>,
}

async fn post_reorder_job(
    State(rt): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
    Json(body): Json<QueueMoveBody>,
) -> Response {
    let mv_str = body.mv.or(body.move_).unwrap_or_default();
    let mv = match mv_str.as_str() {
        "top" => QueueMove::Top,
        "up" => QueueMove::Up,
        "down" => QueueMove::Down,
        _ => return api_err(StatusCode::BAD_REQUEST, "move harus 'up', 'down', atau 'top'"),
    };
    match rt.db.reorder_waiting_queue(&job_id, mv) {
        Ok(Some(queue)) => Json(json!({
            "id": job_id,
            "move": mv_str,
            "queue": queue.iter().map(|e| json!({"id": e.id, "position": e.position})).collect::<Vec<_>>(),
        }))
        .into_response(),
        Ok(None) => api_err(StatusCode::NOT_FOUND, "Job not found"),
        Err(e) => api_err(StatusCode::CONFLICT, e.to_string()),
    }
}

async fn delete_job(State(rt): State<AppState>, AxumPath(job_id): AxumPath<String>) -> Response {
    let job = match rt.db.get_job(&job_id) {
        Ok(Some(j)) => j,
        Ok(None) => return api_err(StatusCode::NOT_FOUND, "Job not found"),
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if job.status == "PROCESSING" {
        return api_err(StatusCode::CONFLICT, "A processing job cannot be deleted");
    }
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let _ = conn.execute("DELETE FROM jobs WHERE id=?", params![job_id]);
    if let Some(job_root) = Path::new(&job.input_path).parent().and_then(|p| p.parent()) {
        if job_root.starts_with(&rt.cfg.jobs_dir) {
            let _ = std::fs::remove_dir_all(job_root);
        }
    }
    Json(json!({ "id": job_id, "status": "DELETED" })).into_response()
}

async fn get_job_images(
    State(rt): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
) -> Response {
    match rt.db.list_images_for_job(&job_id) {
        Ok(imgs) => Json(imgs).into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn get_job_download(
    State(rt): State<AppState>,
    AxumPath(job_id): AxumPath<String>,
) -> Response {
    let job = match rt.db.get_job(&job_id) {
        Ok(Some(j)) => j,
        Ok(None) => return api_err(StatusCode::NOT_FOUND, "Job not found"),
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if job.status != "COMPLETED" && job.status != "REVIEW" {
        return api_err(StatusCode::CONFLICT, "Output is not ready");
    }
    let path = PathBuf::from(&job.output_path);
    let Ok(bytes) = tokio::fs::read(&path).await else {
        return api_err(StatusCode::NOT_FOUND, "Output file missing on disk");
    };
    let title = folder_slug(
        job.options
            .get("title_slug")
            .or_else(|| job.options.get("comic_title"))
            .and_then(|v| v.as_str())
            .unwrap_or("komik"),
        "komik",
    );
    let ch = folder_slug(
        job.options
            .get("chapter")
            .and_then(|v| v.as_str())
            .unwrap_or("1"),
        "1",
    );
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("zip")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "zip" => "application/zip",
        "png" => "image/png",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, mime.parse().unwrap());
    headers.insert(
        header::CONTENT_DISPOSITION,
        format!("attachment; filename=\"{title}-ch-{ch}.{ext}\"")
            .parse()
            .unwrap(),
    );
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    (headers, Body::from(bytes)).into_response()
}

// ── Images, Previews, Regions & Live Editor ────────────────────────────────

#[derive(Deserialize)]
struct PreviewQuery {
    w: Option<u32>,
    crop: Option<String>,
    kind: Option<String>,
}

async fn get_image_preview(
    State(rt): State<AppState>,
    AxumPath(image_id): AxumPath<String>,
    Query(q): Query<PreviewQuery>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let row: Option<(String, Option<String>, i64, i64, f64)> = conn
        .query_row(
            "SELECT output_path, metadata_path, crop_top, crop_bottom, crop_updated_at FROM images WHERE id=?",
            params![image_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((output_path, metadata_path, ct, cb, _)) = row else {
        return api_err(StatusCode::NOT_FOUND, "Image not found");
    };
    let wants_original = q.kind.as_deref() == Some("original");
    let mut source = PathBuf::from(&output_path);
    if wants_original {
        if let Some(ref mpath) = metadata_path {
            let mdir = PathBuf::from(mpath);
            let orig_png = mdir.join("original.png");
            if orig_png.is_file() {
                source = orig_png;
            } else if let Ok(raw_json) = std::fs::read_to_string(mdir.join("pipeline-status.json")) {
                if let Ok(val) = serde_json::from_str::<Value>(&raw_json) {
                    if let Some(inp) = val.get("input").and_then(|v| v.as_str()) {
                        let inp_path = PathBuf::from(inp);
                        if inp_path.is_file() {
                            source = inp_path;
                        }
                    }
                }
            }
        }
    }
    if !source.is_file() {
        return api_err(StatusCode::NOT_FOUND, "Rendered page file not found");
    }
    let max_width = q.w.unwrap_or(680).clamp(120, 1600);
    let wants_crop = q.crop.as_deref() == Some("1");
    let crop = if wants_crop {
        PageCrop {
            crop_top: ct.max(0) as u32,
            crop_bottom: cb.max(0) as u32,
        }
    } else {
        PageCrop::default()
    };
    let kind_suffix = if wants_original { "-orig" } else { "" };
    let suffix = if crop.crop_top > 0 || crop.crop_bottom > 0 {
        format!("{kind_suffix}-c{}-{}", crop.crop_top, crop.crop_bottom)
    } else {
        kind_suffix.to_string()
    };
    let preview_root = PathBuf::from(&output_path);
    let dest = preview_root
        .parent()
        .unwrap_or(Path::new("."))
        .join("previews")
        .join(format!("{image_id}@{max_width}{suffix}.jpg"));

    if let Err(e) = render_preview_jpeg(&source, &dest, max_width, crop) {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    match tokio::fs::read(&dest).await {
        Ok(bytes) => {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, "image/jpeg".parse().unwrap());
            headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
            (headers, Body::from(bytes)).into_response()
        }
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn get_image_regions(
    State(rt): State<AppState>,
    AxumPath(image_id): AxumPath<String>,
) -> Response {
    match rt.db.list_regions_for_image(&image_id) {
        Ok(rows) => Json(rows).into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn copy_bbox_pixels(dst: &mut image::RgbImage, src: &image::RgbImage, region: BBox) {
    let (w, h) = dst.dimensions();
    let r = region.clamp(w.min(src.width()), h.min(src.height()));
    for y in (r.y as u32)..(r.bottom() as u32) {
        for x in (r.x as u32)..(r.right() as u32) {
            dst.put_pixel(x, y, *src.get_pixel(x, y));
        }
    }
}

#[derive(Deserialize)]
struct CreateRegionBody {
    translation: Option<String>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    #[serde(rename = "fontSize")]
    font_size: Option<u32>,
    alignment: Option<String>,
    #[serde(rename = "lineSpacing")]
    line_spacing: Option<f32>,
    #[serde(rename = "fontStyle")]
    font_style: Option<String>,
    #[serde(rename = "cleanBackground")]
    clean_background: Option<bool>,
    #[serde(rename = "textColor")]
    text_color: Option<[u8; 3]>,
    #[serde(rename = "strokeWidth")]
    stroke_width: Option<u32>,
    #[serde(rename = "strokeColor")]
    stroke_color: Option<[u8; 3]>,
}

async fn post_image_region(
    State(rt): State<AppState>,
    AxumPath(image_id): AxumPath<String>,
    Json(body): Json<CreateRegionBody>,
) -> Response {
    let translation = body.translation.unwrap_or_default().trim().to_string();
    if translation.is_empty() || translation.len() > 2000 {
        return api_err(StatusCode::BAD_REQUEST, "Valid translation is required");
    }
    if body.x < 0 || body.y < 0 || body.width < 12 || body.height < 12 {
        return api_err(
            StatusCode::BAD_REQUEST,
            "Invalid region dimensions (minimum 12x12)",
        );
    }
    let fs = body.font_size.unwrap_or(22);
    let ls = body.line_spacing.unwrap_or(0.05);
    let align = body.alignment.unwrap_or_else(|| "center".into());
    if !(8..=96).contains(&fs)
        || !(0.0..=1.0).contains(&ls)
        || !matches!(align.as_str(), "left" | "center" | "right")
    {
        return api_err(StatusCode::BAD_REQUEST, "Invalid typesetting controls");
    }
    let font_style = body
        .font_style
        .as_deref()
        .map(FontStyle::from_str_lossy)
        .unwrap_or_default();
    let clean_bg = body.clean_background.unwrap_or(true);
    let text_color = body.text_color.unwrap_or([15, 15, 15]);
    let stroke_width = body.stroke_width.unwrap_or(0).min(12);
    let stroke_color = body.stroke_color.unwrap_or(text_color);

    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let row: Option<(String, String, String, String)> = conn
        .query_row(
            "SELECT i.output_path, COALESCE(i.metadata_path,''), j.id, j.output_path
             FROM images i JOIN jobs j ON j.id=i.job_id WHERE i.id=?",
            params![image_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((output_path, meta_path, job_id, job_output_path)) = row else {
        return api_err(StatusCode::NOT_FOUND, "Image not found");
    };

    let out_pb = PathBuf::from(&output_path);
    let mut img = match image::open(&out_pb) {
        Ok(i) => i.to_rgb8(),
        Err(e) => return api_err(StatusCode::CONFLICT, format!("Failed to open page image: {e}")),
    };
    let (w, h) = img.dimensions();
    let bbox = BBox::new(body.x, body.y, body.width, body.height).clamp(w, h);
    if bbox.width < 12 || bbox.height < 12 {
        return api_err(StatusCode::BAD_REQUEST, "Region lies outside image bounds");
    }

    let cleaned_path = PathBuf::from(&meta_path).join("cleaned.png");
    let mut clean_method = "none".to_string();
    if clean_bg {
        match rt.clean.clean_rect_for_editor(&mut img, bbox) {
            Ok(method) => clean_method = method,
            Err(e) => {
                warn!(image_id, error = %e, "Editor rect clean failed");
                return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
        }
        if let Err(e) = img.save(&out_pb) {
            return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
        if cleaned_path.is_file() {
            if let Ok(cleaned_dyn) = image::open(&cleaned_path) {
                let mut cleaned_img = cleaned_dyn.to_rgb8();
                copy_bbox_pixels(&mut cleaned_img, &img, bbox);
                let _ = cleaned_img.save(&cleaned_path);
            }
        }
    }

    let upper_tl = translation.to_uppercase();
    let region_id = format!("manual-{}", &Uuid::new_v4().simple().to_string()[..12]);
    let meta = json!({
        "bbox": bbox,
        "font_size": fs,
        "editor_font_size": fs,
        "editor_line_spacing": ls,
        "editor_alignment": align,
        "editor_font_style": font_style.as_str(),
        "is_manual": true,
        "clean_background": clean_bg,
        "clean_method": clean_method,
        "text_color": text_color,
        "stroke_width": stroke_width,
        "stroke_fill": stroke_color,
    });

    if let Err(e) = conn.execute(
        "INSERT INTO regions(id, image_id, source_text, translation, bbox_json, status, metadata_json)
         VALUES(?, ?, '[manual]', ?, ?, 'TYPESET', ?)",
        params![
            region_id,
            image_id,
            upper_tl,
            serde_json::to_string(&bbox).unwrap(),
            serde_json::to_string(&meta).unwrap()
        ],
    ) {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let _ = conn.execute(
        "UPDATE images SET region_count = region_count + 1 WHERE id=?",
        params![image_id],
    );

    let params_render = SingleRegionRenderParams {
        bbox,
        original_bbox: bbox,
        translation: upper_tl.clone(),
        font_size: fs,
        line_spacing: ls,
        alignment: TextAlign::from_str_lossy(&align),
        font_style,
        skip_cleaned_restore: true,
        text_color,
        stroke_width,
        stroke_color,
    };
    if let Err(e) = rt
        .typeset
        .render_single_region(&cleaned_path, &out_pb, &params_render)
    {
        return api_err(StatusCode::CONFLICT, e.to_string());
    }

    let _ = rebuild_job_archive(&rt, &job_id, Path::new(&job_output_path));
    (
        StatusCode::CREATED,
        Json(json!({
            "id": region_id,
            "image_id": image_id,
            "source_text": "[manual]",
            "translation": upper_tl,
            "bbox": bbox,
            "status": "TYPESET",
            "metadata": meta,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct PatchRegionBody {
    translation: Option<String>,
    x: Option<i32>,
    y: Option<i32>,
    width: Option<i32>,
    height: Option<i32>,
    #[serde(rename = "fontSize")]
    font_size: Option<u32>,
    alignment: Option<String>,
    #[serde(rename = "lineSpacing")]
    line_spacing: Option<f32>,
    #[serde(rename = "fontStyle")]
    font_style: Option<String>,
    #[serde(rename = "cleanBackground")]
    clean_background: Option<bool>,
    #[serde(rename = "textColor")]
    text_color: Option<[u8; 3]>,
    #[serde(rename = "strokeWidth")]
    stroke_width: Option<u32>,
    #[serde(rename = "strokeColor")]
    stroke_color: Option<[u8; 3]>,
}

async fn patch_region(
    State(rt): State<AppState>,
    AxumPath(region_id): AxumPath<String>,
    Json(body): Json<PatchRegionBody>,
) -> Response {
    let translation = body.translation.unwrap_or_default().trim().to_string();
    if translation.is_empty() || translation.len() > 2000 {
        return api_err(StatusCode::BAD_REQUEST, "Valid translation is required");
    }
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT bbox_json, metadata_json FROM regions WHERE id=?",
            params![region_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((bbox_raw, meta_raw)) = row else {
        return api_err(StatusCode::NOT_FOUND, "Region not found");
    };
    let mut bbox: BBox = serde_json::from_str(&bbox_raw).unwrap_or(BBox::new(0, 0, 100, 40));
    let mut meta: Value = serde_json::from_str(&meta_raw).unwrap_or_else(|_| json!({}));
    if let Some(x) = body.x {
        bbox.x = x;
    }
    if let Some(y) = body.y {
        bbox.y = y;
    }
    if let Some(w) = body.width {
        bbox.width = w;
    }
    if let Some(h) = body.height {
        bbox.height = h;
    }
    if bbox.x < 0 || bbox.y < 0 || bbox.width < 10 || bbox.height < 10 {
        return api_err(StatusCode::BAD_REQUEST, "Invalid region dimensions");
    }
    let fs = body
        .font_size
        .or_else(|| {
            meta.get("editor_font_size")
                .or_else(|| meta.get("font_size"))
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
        })
        .unwrap_or(20);
    let ls = body
        .line_spacing
        .or_else(|| meta.get("editor_line_spacing").and_then(|v| v.as_f64()).map(|v| v as f32))
        .unwrap_or(0.05);
    let align = body
        .alignment
        .or_else(|| meta.get("editor_alignment").and_then(|v| v.as_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| "center".into());
    if !(8..=96).contains(&fs)
        || !(0.0..=1.0).contains(&ls)
        || !matches!(align.as_str(), "left" | "center" | "right")
    {
        return api_err(StatusCode::BAD_REQUEST, "Invalid typesetting controls");
    }
    meta["editor_font_size"] = json!(fs);
    meta["editor_line_spacing"] = json!(ls);
    meta["editor_alignment"] = json!(align);
    if let Some(style_raw) = body.font_style.as_deref() {
        let style = FontStyle::from_str_lossy(style_raw);
        meta["editor_font_style"] = json!(style.as_str());
    }
    if let Some(cb) = body.clean_background {
        meta["clean_background"] = json!(cb);
    }
    if let Some(tc) = body.text_color {
        meta["text_color"] = json!(tc);
    }
    if let Some(sw) = body.stroke_width {
        meta["stroke_width"] = json!(sw.min(12));
    }
    if let Some(sc) = body.stroke_color {
        meta["stroke_fill"] = json!(sc);
    }
    let upper_tl = translation.to_uppercase();
    if let Err(e) = conn.execute(
        "UPDATE regions SET translation=?, bbox_json=?, metadata_json=?, status='EDITED' WHERE id=?",
        params![
            upper_tl,
            serde_json::to_string(&bbox).unwrap(),
            serde_json::to_string(&meta).unwrap(),
            region_id
        ],
    ) {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    Json(json!({
        "id": region_id,
        "translation": upper_tl,
        "bbox": bbox,
        "metadata": meta,
        "status": "EDITED",
    }))
    .into_response()
}

async fn delete_region(
    State(rt): State<AppState>,
    AxumPath(region_id): AxumPath<String>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let row: Option<(String, String, String, String, String, String, String)> = conn
        .query_row(
            "SELECT r.image_id, r.bbox_json, r.metadata_json, i.output_path, COALESCE(i.metadata_path,''), j.id, j.output_path
             FROM regions r JOIN images i ON i.id=r.image_id JOIN jobs j ON j.id=i.job_id
             WHERE r.id=?",
            params![region_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((image_id, bbox_raw, meta_raw, output_path, meta_path, job_id, job_output_path)) = row else {
        return api_err(StatusCode::NOT_FOUND, "Region not found");
    };
    let bbox: BBox = serde_json::from_str(&bbox_raw).unwrap_or(BBox::new(0, 0, 100, 40));
    let meta: Value = serde_json::from_str(&meta_raw).unwrap_or_else(|_| json!({}));
    let original_bbox: BBox = meta
        .get("bbox")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(bbox);
    let clean_bg = meta
        .get("clean_background")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let out_pb = PathBuf::from(&output_path);
    let cleaned_path = PathBuf::from(&meta_path).join("cleaned.png");
    if out_pb.is_file() {
        if let Ok(out_dyn) = image::open(&out_pb) {
            let mut out_img = out_dyn.to_rgb8();
            let (w, h) = out_img.dimensions();
            let restore_box = original_bbox.union(&bbox).expand(8, 8, w, h);
            if cleaned_path.is_file() {
                if let Ok(cleaned_dyn) = image::open(&cleaned_path) {
                    let cleaned_img = cleaned_dyn.to_rgb8();
                    copy_bbox_pixels(&mut out_img, &cleaned_img, restore_box);
                    let _ = out_img.save(&out_pb);
                }
            } else if clean_bg {
                if rt.clean.clean_rect_for_editor(&mut out_img, restore_box).is_ok() {
                    let _ = out_img.save(&out_pb);
                }
            }
        }
    }

    if let Err(e) = conn.execute("DELETE FROM regions WHERE id=?", params![region_id]) {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    let _ = conn.execute(
        "UPDATE images SET region_count = MAX(0, region_count - 1) WHERE id=?",
        params![image_id],
    );
    let review_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM regions r JOIN images i ON i.id=r.image_id WHERE i.job_id=? AND r.status='NEEDS_REVIEW'",
            params![job_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let _ = conn.execute(
        "UPDATE jobs SET review_count=?, status=CASE WHEN ?=0 AND status='REVIEW' THEN 'COMPLETED' ELSE status END, updated_at=? WHERE id=?",
        params![review_count, review_count, now_unix_f64(), job_id],
    );
    let _ = rebuild_job_archive(&rt, &job_id, Path::new(&job_output_path));

    Json(json!({
        "deleted": true,
        "id": region_id,
        "imageId": image_id,
        "reviewCount": review_count,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct CropBody {
    #[serde(rename = "cropTop")]
    crop_top: Option<i64>,
    #[serde(rename = "cropBottom")]
    crop_bottom: Option<i64>,
    #[serde(rename = "applyToAll")]
    apply_to_all: Option<bool>,
}

async fn patch_image_crop(
    State(rt): State<AppState>,
    AxumPath(image_id): AxumPath<String>,
    Json(body): Json<CropBody>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let row: Option<(i64, String, String, String)> = conn
        .query_row(
            "SELECT COALESCE(i.height,0), i.output_path, j.id, j.output_path
             FROM images i JOIN jobs j ON j.id = i.job_id WHERE i.id=?",
            params![image_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((height, _out_path, job_id, job_output_path)) = row else {
        return api_err(StatusCode::NOT_FOUND, "Image not found");
    };
    let ct = body.crop_top.unwrap_or(0);
    let cb = body.crop_bottom.unwrap_or(0);
    if ct < 0 || cb < 0 || (height > 0 && ct + cb > height - 1) {
        return api_err(
            StatusCode::BAD_REQUEST,
            format!("Potongan ({ct}+{cb}) melebihi tinggi halaman ({height}px)."),
        );
    }
    let now = now_unix_f64();
    let applied = if body.apply_to_all.unwrap_or(false) {
        conn.execute(
            "UPDATE images SET crop_top=?, crop_bottom=?, crop_updated_at=? WHERE job_id=?",
            params![ct, cb, now, job_id],
        )
        .unwrap_or(0)
    } else {
        conn.execute(
            "UPDATE images SET crop_top=?, crop_bottom=?, crop_updated_at=? WHERE id=?",
            params![ct, cb, now, image_id],
        )
        .unwrap_or(0)
    };
    let archive_rebuilt = rebuild_job_archive(&rt, &job_id, Path::new(&job_output_path)).is_ok();
    Json(json!({
        "imageId": image_id,
        "cropTop": ct,
        "cropBottom": cb,
        "appliedTo": applied,
        "archiveRebuilt": archive_rebuilt,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct RenderBody {
    #[serde(rename = "regionId")]
    region_id: Option<String>,
}

async fn post_image_render(
    State(rt): State<AppState>,
    AxumPath(image_id): AxumPath<String>,
    Json(body): Json<RenderBody>,
) -> Response {
    let Some(region_id) = body.region_id.filter(|s| !s.is_empty()) else {
        return api_err(StatusCode::BAD_REQUEST, "regionId is required");
    };
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let row: Option<(String, String, String, String, String, String, String)> = conn
        .query_row(
            "SELECT r.translation, r.bbox_json, r.metadata_json, i.output_path, COALESCE(i.metadata_path,''), j.output_path, j.id
             FROM regions r JOIN images i ON i.id=r.image_id JOIN jobs j ON j.id=i.job_id
             WHERE r.id=? AND r.image_id=?",
            params![region_id, image_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((translation, bbox_raw, meta_raw, output_path, meta_path, job_output_path, job_id)) = row else {
        return api_err(StatusCode::NOT_FOUND, "Region not found");
    };
    let mut meta: Value = serde_json::from_str(&meta_raw).unwrap_or_else(|_| json!({}));
    if meta.get("reason").and_then(|v| v.as_str()) == Some("REMOVAL_NOT_SAFE") {
        return api_err(
            StatusCode::CONFLICT,
            "Region removal is unsafe and must remain original",
        );
    }
    let bbox: BBox = serde_json::from_str(&bbox_raw).unwrap_or(BBox::new(0, 0, 100, 40));
    let original_bbox: BBox = meta
        .get("bbox")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(bbox);
    let cleaned_path = PathBuf::from(&meta_path).join("cleaned.png");
    let out_pb = PathBuf::from(&output_path);
    let clean_bg = meta
        .get("clean_background")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let is_manual = meta
        .get("is_manual")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let skip_cleaned_restore = !cleaned_path.is_file() || (is_manual && !clean_bg);
    if !cleaned_path.is_file() && clean_bg {
        if let Ok(out_dyn) = image::open(&out_pb) {
            let mut out_img = out_dyn.to_rgb8();
            let (w, h) = out_img.dimensions();
            let restore_box = original_bbox.union(&bbox).expand(4, 4, w, h);
            if let Err(e) = rt.clean.clean_rect_for_editor(&mut out_img, restore_box) {
                return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
            if let Err(e) = out_img.save(&out_pb) {
                return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
            }
        }
    }

    let color = parse_rgb_json(meta.get("text_color")).unwrap_or([15, 15, 15]);
    let stroke_color = parse_rgb_json(meta.get("stroke_fill")).unwrap_or(color);
    let font_style = meta
        .get("editor_font_style")
        .and_then(|v| v.as_str())
        .map(FontStyle::from_str_lossy)
        .unwrap_or_default();
    let params_render = SingleRegionRenderParams {
        bbox,
        original_bbox,
        translation,
        font_size: meta
            .get("editor_font_size")
            .or_else(|| meta.get("font_size"))
            .and_then(|v| v.as_u64())
            .unwrap_or(20) as u32,
        line_spacing: meta
            .get("editor_line_spacing")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.05) as f32,
        alignment: TextAlign::from_str_lossy(
            meta.get("editor_alignment")
                .and_then(|v| v.as_str())
                .unwrap_or("center"),
        ),
        font_style,
        skip_cleaned_restore,
        text_color: color,
        stroke_width: meta.get("stroke_width").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
        stroke_color,
    };

    if let Err(e) = rt
        .typeset
        .render_single_region(&cleaned_path, &out_pb, &params_render)
    {
        return api_err(StatusCode::CONFLICT, e.to_string());
    }

    let _ = rebuild_job_archive(&rt, &job_id, Path::new(&job_output_path));
    // Persist latest rendered bbox into metadata_json["bbox"] so repeated drags erase the prior render cleanly.
    meta["bbox"] = json!(bbox);
    let _ = conn.execute(
        "UPDATE regions SET status='TYPESET', metadata_json=? WHERE id=?",
        params![serde_json::to_string(&meta).unwrap(), region_id],
    );
    let review_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM regions r JOIN images i ON i.id=r.image_id WHERE i.job_id=? AND r.status='NEEDS_REVIEW'",
            params![job_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let _ = conn.execute(
        "UPDATE jobs SET review_count=?, status=CASE WHEN ?=0 AND status='REVIEW' THEN 'COMPLETED' ELSE status END, updated_at=? WHERE id=?",
        params![review_count, review_count, now_unix_f64(), job_id],
    );

    Json(json!({
        "imageId": image_id,
        "regionId": region_id,
        "status": "TYPESET",
        "reviewCount": review_count,
    }))
    .into_response()
}

async fn get_image_download(
    State(rt): State<AppState>,
    AxumPath(image_id): AxumPath<String>,
) -> Response {
    let conn = match rt.db.open() {
        Ok(c) => c,
        Err(e) => return api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let row: Option<(String, String, i64, i64)> = conn
        .query_row(
            "SELECT output_path, filename, crop_top, crop_bottom FROM images WHERE id=?",
            params![image_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .unwrap_or(None);
    let Some((output_path, filename, ct, cb)) = row else {
        return api_err(StatusCode::NOT_FOUND, "Image not found");
    };
    let source = PathBuf::from(&output_path);
    let dl_dir = source.parent().unwrap_or(Path::new(".")).join("downloads");
    let written = match export_single_page_download(
        &source,
        &dl_dir,
        PageCrop {
            crop_top: ct.max(0) as u32,
            crop_bottom: cb.max(0) as u32,
        },
    ) {
        Ok(p) => p,
        Err(e) => return api_err(StatusCode::CONFLICT, e.to_string()),
    };
    let Ok(bytes) = tokio::fs::read(&written).await else {
        return api_err(StatusCode::INTERNAL_SERVER_ERROR, "Failed to read export");
    };
    let is_zip = written.extension().and_then(|e| e.to_str()) == Some("zip");
    let stem = folder_slug(
        Path::new(&filename)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("page"),
        "page",
    );
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        if is_zip { "application/zip" } else { "image/webp" }
            .parse()
            .unwrap(),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        format!("attachment; filename=\"{stem}.{}\"", if is_zip { "zip" } else { "webp" })
            .parse()
            .unwrap(),
    );
    (headers, Body::from(bytes)).into_response()
}

fn rebuild_job_archive(rt: &PipelineRuntime, job_id: &str, job_output: &Path) -> Result<()> {
    if job_output.extension().and_then(|e| e.to_str()) != Some("zip") {
        return Ok(());
    }
    let imgs = rt.db.list_images_for_job(job_id)?;
    let mut pages = Vec::new();
    let mut crops = HashMap::new();
    for img in imgs {
        if let Some(p) = img.output_path {
            let pb = PathBuf::from(&p);
            if pb.is_file() {
                crops.insert(
                    p.clone(),
                    PageCrop {
                        crop_top: img.crop_top.max(0) as u32,
                        crop_bottom: img.crop_bottom.max(0) as u32,
                    },
                );
                pages.push(pb);
            }
        }
    }
    if !pages.is_empty() {
        if let Err(e) = build_chapter_webp_archive(&pages, &crops, job_output) {
            warn!(job_id, error = %e, "Failed to rebuild chapter archive");
            return Err(e);
        }
    }
    Ok(())
}

fn parse_rgb_json(val: Option<&Value>) -> Option<[u8; 3]> {
    let arr = val?.as_array()?;
    if arr.len() < 3 {
        return None;
    }
    Some([
        arr[0].as_u64()? as u8,
        arr[1].as_u64()? as u8,
        arr[2].as_u64()? as u8,
    ])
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

// ── Native Comic RAW Downloader & Local Downloads Browser ──────────────────

pub(crate) fn resolve_comic_book_identity(
    rt: &PipelineRuntime,
    comic_id: &str,
) -> Option<(String, String, String)> {
    let cid = comic_id.trim();
    if cid.is_empty() {
        return None;
    }
    let conn = rt.db.open().ok()?;
    conn.query_row(
        "SELECT id, title, slug FROM comics WHERE id = ? LIMIT 1",
        params![cid],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
    )
    .optional()
    .ok()
    .flatten()
}

pub(crate) fn enqueue_chapter_from_local_dir(
    rt: &PipelineRuntime,
    src_dir: &Path,
    title_in: &str,
    chapter_in: &str,
    provider_in: Option<&str>,
    raw_mode_in: Option<&str>,
    comic_id_in: Option<&str>,
) -> Result<comic_core::JobRow> {
    let mut files: Vec<PathBuf> = Vec::new();
    for ent in std::fs::read_dir(src_dir)? {
        let ent = ent?;
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if SUPPORTED_INPUT_EXTS.contains(&ext.as_str()) {
            files.push(p);
        }
    }
    files.sort_by(|a, b| {
        let an = a.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|s| s.to_str()).unwrap_or("");
        crate::downloader::natural_cmp(an, bn)
    });
    if files.is_empty() {
        return Err(anyhow::anyhow!(
            "Tidak ada file gambar valid di {}",
            src_dir.display()
        ));
    }

    let explicit_book = comic_id_in.and_then(|cid| resolve_comic_book_identity(rt, cid));
    let (explicit_cid, title, title_slug) = if let Some((cid, b_title, b_slug)) = explicit_book {
        (Some(cid), b_title, b_slug)
    } else {
        let mut t = title_in.trim().to_string();
        if t.is_empty() {
            t = "Tanpa Judul".to_string();
        }
        let candidate_slug = folder_slug(&t, "komik");
        // Prefer exact existing comic title in Rak Komik if slug matches (keeps casing & memory consistent)
        if let Ok(conn) = rt.db.open() {
            if let Ok(Some((existing_id, existing_title, existing_slug))) = conn
                .query_row(
                    "SELECT id, title, slug FROM comics WHERE lower(slug) = lower(?) LIMIT 1",
                    params![candidate_slug],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()
            {
                if !existing_title.trim().is_empty() {
                    return enqueue_chapter_from_local_dir_resolved(
                        rt,
                        &files,
                        existing_title,
                        existing_slug,
                        Some(existing_id),
                        chapter_in,
                        provider_in,
                        raw_mode_in,
                    );
                }
            }
        }
        let slug = folder_slug(&t, "komik");
        (None, t, slug)
    };

    enqueue_chapter_from_local_dir_resolved(
        rt,
        &files,
        title,
        title_slug,
        explicit_cid,
        chapter_in,
        provider_in,
        raw_mode_in,
    )
}

#[allow(clippy::too_many_arguments)]
fn enqueue_chapter_from_local_dir_resolved(
    rt: &PipelineRuntime,
    files: &[PathBuf],
    title: String,
    title_slug: String,
    explicit_cid: Option<String>,
    chapter_in: &str,
    provider_in: Option<&str>,
    raw_mode_in: Option<&str>,
) -> Result<comic_core::JobRow> {
    let chapter = chapter_in.trim();
    let chapter = if chapter.is_empty() { "1" } else { chapter }.to_string();
    let ch_slug = folder_slug(&chapter, "1");

    let job_uuid = Uuid::new_v4().to_string();
    let job_root = rt
        .cfg
        .jobs_dir
        .join("library")
        .join(&title_slug)
        .join(format!("chapter-{ch_slug}"))
        .join(&job_uuid);
    let original_dir = job_root.join("original");
    let output_dir = job_root.join("output");
    std::fs::create_dir_all(&original_dir)?;
    std::fs::create_dir_all(&output_dir)?;

    let mut staged_files = Vec::with_capacity(files.len());
    let mut original_names = Vec::with_capacity(files.len());
    for (idx, src) in files.iter().enumerate() {
        let fname = src
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("page.webp");
        original_names.push(fname.to_string());
        let dest = original_dir.join(format!("{:03}_{}", idx + 1, fname));
        if let Err(e) = std::fs::copy(src, &dest) {
            let _ = std::fs::remove_dir_all(&job_root);
            return Err(e.into());
        }
        staged_files.push(dest);
    }

    let first_input = staged_files[0].clone();
    let output_zip = output_dir.join("chapter-translated.zip");
    let provider = provider_in
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&rt.cfg.default_provider)
        .to_string();
    let raw_mode = raw_mode_in
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("original")
        .to_string();

    let mut options = json!({
        "provider": provider,
        "comic_title": title,
        "title_slug": title_slug,
        "chapter": chapter,
        "pipeline_engine": "v5",
        "layout_engine": "v5",
        "hybrid_mode": rt.clean.active_inpaint_mode_label(),
        "raw_input_mode": raw_mode,
        "clean_only": false,
        "min_y": 0,
        "crop_top": 0,
        "crop_bottom": 0,
        "original_filename": format!("{} images", original_names.len()),
        "original_names": original_names,
        "input_files": staged_files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect::<Vec<_>>(),
    });

    if let Ok(conn) = rt.db.open() {
        if let Some(resolved_cid) = ensure_comic_book_for_job(
            &conn,
            &title,
            &title_slug,
            explicit_cid.as_deref(),
            now_unix_f64(),
        ) {
            options["comic_id"] = json!(resolved_cid);
        }
    }

    match rt
        .db
        .enqueue_job(&first_input, &output_zip, Some(&output_zip), &options)
    {
        Ok(job) => Ok(job),
        Err(e) => {
            let _ = std::fs::remove_dir_all(&job_root);
            Err(e)
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ComicRawLink {
    source: String,
    #[serde(alias = "mangaId")]
    manga_id: String,
    #[serde(default, alias = "rawTitle")]
    raw_title: String,
    #[serde(default)]
    cover: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

fn raw_link_setting_key(comic_id: &str) -> String {
    format!("comic_raw_link:{}", comic_id.trim())
}

async fn get_comic_raw_link(
    State(rt): State<AppState>,
    AxumPath(comic_id): AxumPath<String>,
) -> Response {
    if resolve_comic_book_identity(&rt, &comic_id).is_none() {
        return api_err(StatusCode::NOT_FOUND, "Buku komik tidak ditemukan");
    }
    let key = raw_link_setting_key(&comic_id);
    let raw = rt.db.get_setting(&key, "").unwrap_or_default();
    if raw.trim().is_empty() {
        return Json(json!({ "linked": false, "link": null })).into_response();
    }
    match serde_json::from_str::<ComicRawLink>(&raw) {
        Ok(link) => Json(json!({ "linked": true, "link": link })).into_response(),
        Err(_) => Json(json!({ "linked": false, "link": null })).into_response(),
    }
}

async fn put_comic_raw_link(
    State(rt): State<AppState>,
    AxumPath(comic_id): AxumPath<String>,
    Json(mut body): Json<ComicRawLink>,
) -> Response {
    if resolve_comic_book_identity(&rt, &comic_id).is_none() {
        return api_err(StatusCode::NOT_FOUND, "Buku komik tidak ditemukan");
    }
    body.source = body.source.trim().to_string();
    body.manga_id = body.manga_id.trim().to_string();
    body.raw_title = body.raw_title.trim().to_string();
    if body.source.is_empty() || body.manga_id.is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "source dan manga_id wajib diisi");
    }
    let key = raw_link_setting_key(&comic_id);
    match serde_json::to_string(&body)
        .map_err(anyhow::Error::from)
        .and_then(|serialized| rt.db.set_setting(&key, &serialized))
    {
        Ok(()) => Json(json!({ "linked": true, "link": body })).into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn delete_comic_raw_link(
    State(rt): State<AppState>,
    AxumPath(comic_id): AxumPath<String>,
) -> Response {
    let key = raw_link_setting_key(&comic_id);
    if let Ok(conn) = rt.db.open() {
        let _ = conn.execute("DELETE FROM settings WHERE key = ?", params![key]);
    }
    Json(json!({ "linked": false, "link": null })).into_response()
}

async fn get_downloader_sources(State(rt): State<AppState>) -> Response {
    if !crate::downloader::DownloaderState::is_configured(&rt.cfg) {
        return Json(json!({
            "configured": false,
            "sources": [],
            "default": "mangadex",
            "downloads_dir": rt.cfg.raw_downloads_dir.to_string_lossy().to_string(),
        }))
        .into_response();
    }
    match rt.downloader.fetch_sources(&rt.cfg).await {
        Ok(val) => Json(val).into_response(),
        Err(e) => api_err(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

#[derive(Deserialize)]
struct DownloaderSearchQuery {
    q: Option<String>,
    source: Option<String>,
}

async fn get_downloader_search(
    State(rt): State<AppState>,
    Query(q): Query<DownloaderSearchQuery>,
) -> Response {
    let query = q.q.unwrap_or_default().trim().to_string();
    if query.is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "Kata kunci pencarian (q) wajib diisi");
    }
    let source = q
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("mangadex");
    match rt.downloader.search(&rt.cfg, &query, source).await {
        Ok(val) => Json(val).into_response(),
        Err(e) => api_err(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

#[derive(Deserialize)]
struct DownloaderChaptersQuery {
    source: Option<String>,
    manga_id: Option<String>,
    #[serde(rename = "mangaId")]
    manga_id_camel: Option<String>,
}

async fn get_downloader_chapters(
    State(rt): State<AppState>,
    Query(q): Query<DownloaderChaptersQuery>,
) -> Response {
    let manga_id = q
        .manga_id
        .or(q.manga_id_camel)
        .unwrap_or_default()
        .trim()
        .to_string();
    if manga_id.is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "manga_id wajib diisi");
    }
    let source = q
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("mangadex");
    match rt.downloader.chapters(&rt.cfg, source, &manga_id).await {
        Ok(val) => Json(val).into_response(),
        Err(e) => api_err(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

async fn get_downloader_tasks(State(rt): State<AppState>) -> Response {
    Json(rt.downloader.list_tasks()).into_response()
}

async fn post_downloader_download(
    State(rt): State<AppState>,
    Json(body): Json<crate::downloader::DownloadRequest>,
) -> Response {
    if !crate::downloader::DownloaderState::is_configured(&rt.cfg) {
        return api_err(
            StatusCode::BAD_REQUEST,
            "RAW_API_URL / RAW_API_KEY belum terkonfigurasi di server",
        );
    }
    let has_title = body
        .title
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    let has_manga = body
        .manga_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    if !has_title && !has_manga {
        return api_err(
            StatusCode::BAD_REQUEST,
            "Isi minimal judul komik atau pilih komik dari hasil pencarian",
        );
    }
    let task = crate::downloader::DownloaderState::spawn_download(rt, body);
    (StatusCode::ACCEPTED, Json(task)).into_response()
}

async fn get_downloader_local(State(rt): State<AppState>) -> Response {
    let items = crate::downloader::list_local_downloads(&rt.cfg.raw_downloads_dir);
    Json(json!({
        "downloads_dir": rt.cfg.raw_downloads_dir.to_string_lossy().to_string(),
        "comics": items,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct DeleteLocalQuery {
    slug: Option<String>,
    chapter: Option<String>,
}

async fn delete_downloader_local(
    State(rt): State<AppState>,
    Query(q): Query<DeleteLocalQuery>,
) -> Response {
    let slug = q.slug.unwrap_or_default().trim().to_string();
    if slug.is_empty() {
        return api_err(StatusCode::BAD_REQUEST, "slug wajib diisi");
    }
    match crate::downloader::delete_local_download(
        &rt.cfg.raw_downloads_dir,
        &slug,
        q.chapter.as_deref(),
    ) {
        Ok(()) => Json(json!({ "ok": true, "slug": slug, "chapter": q.chapter })).into_response(),
        Err(e) => api_err(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

#[derive(Deserialize)]
struct EnqueueLocalBody {
    slug: String,
    #[serde(alias = "chapterDir")]
    chapter_dir: String,
    title: Option<String>,
    chapter: Option<String>,
    provider: Option<String>,
    #[serde(alias = "rawMode")]
    raw_mode: Option<String>,
    #[serde(default, alias = "comicId")]
    comic_id: Option<String>,
}

async fn post_downloader_enqueue_local(
    State(rt): State<AppState>,
    Json(body): Json<EnqueueLocalBody>,
) -> Response {
    let dir = match crate::downloader::resolve_local_chapter_dir(
        &rt.cfg.raw_downloads_dir,
        body.slug.trim(),
        body.chapter_dir.trim(),
    ) {
        Ok(d) => d,
        Err(e) => return api_err(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let title = body
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| crate::downloader::slug_to_title(body.slug.trim()));
    let chapter = body
        .chapter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            body.chapter_dir
                .trim()
                .strip_prefix("chapter-")
                .or_else(|| body.chapter_dir.trim().strip_prefix("ch-"))
                .unwrap_or(body.chapter_dir.trim())
                .to_string()
        });
    match enqueue_chapter_from_local_dir(
        &rt,
        &dir,
        &title,
        &chapter,
        body.provider.as_deref(),
        body.raw_mode.as_deref(),
        body.comic_id.as_deref(),
    ) {
        Ok(job) => (StatusCode::CREATED, Json(job)).into_response(),
        Err(e) => api_err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Method;
    use comic_core::AppConfig;
    use tower::ServiceExt;

    fn test_runtime(dir: &Path, token: Option<&str>) -> Arc<PipelineRuntime> {
        let mut cfg = AppConfig::from_env();
        cfg.root_dir = dir.to_path_buf();
        cfg.db_path = dir.join("translator.sqlite3");
        cfg.jobs_dir = dir.join("jobs");
        cfg.incoming_dir = dir.join("incoming");
        cfg.memory_dir = dir.join("memory");
        cfg.memory_analysis_dir = dir.join("memory-analysis");
        cfg.api_token = token.map(|s| s.to_string());
        let workspace_assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        cfg.typeset_font = workspace_assets.join("fonts/wildwords/CC Wild Words Roman.ttf");
        cfg.typeset_font_italic = workspace_assets.join("fonts/wildwords/CC Wild Words Italic.ttf");
        cfg.typeset_font_bold_italic =
            workspace_assets.join("fonts/wildwords/CC Wild Words Bold Italic.ttf");
        cfg.logo_stamp_path = workspace_assets.join("branding/watermark.png");
        PipelineRuntime::build(cfg).unwrap()
    }

    #[tokio::test]
    async fn serves_web_app_and_enforces_bearer_auth_on_api() {
        let dir = tempfile::tempdir().unwrap();
        let rt = test_runtime(dir.path(), Some("secret-tok"));
        let app = build_router(rt);

        // Web App UI at `/` is publicly accessible and sets HttpOnly session cookie
        let res = app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let set_cookie = res
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(set_cookie.contains("ryu_session=secret-tok"));

        // `/api/system/status` without token or cookie -> 401
        let unauth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/system/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // `/api/system/status` with HttpOnly session cookie -> 200
        let cookie_ok = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/system/status")
                    .header(header::COOKIE, "ryu_session=secret-tok")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cookie_ok.status(), StatusCode::OK);

        // `/api/system/status` with valid Bearer token -> 200
        let ok = app
            .oneshot(
                Request::builder()
                    .uri("/api/system/status")
                    .header(header::AUTHORIZATION, "Bearer secret-tok")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn crud_comics_chapters_and_settings_via_rest_api() {
        let dir = tempfile::tempdir().unwrap();
        let rt = test_runtime(dir.path(), None);
        let app = build_router(rt);

        // Create comic
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/comics")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"title":"Solo Leveling Test"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);

        // Patch setting
        let res = app
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri("/api/settings")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"ninerouter_model":"ag/gemini-3.5-flash-low","minimum_free_ram_mb":512,"auto_cleanup_enabled":true,"auto_cleanup_days":14}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn manual_region_crud_render_and_cleanup_api() {
        let dir = tempfile::tempdir().unwrap();
        let rt = test_runtime(dir.path(), None);

        // Seed a finished job with a blank white page image and redundant intermediate PNG
        let job_root = rt.cfg.jobs_dir.join("library/sample/chapter-1/j1");
        let orig_dir = job_root.join("original");
        let out_dir = job_root.join("output");
        let pmeta = job_root.join("metadata/page-001");
        std::fs::create_dir_all(&orig_dir).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();
        std::fs::create_dir_all(&pmeta).unwrap();

        let inp = orig_dir.join("001.png");
        let out_png = out_dir.join("001.png");
        let out_zip = out_dir.join("chapter-translated.zip");
        let blank = image::RgbImage::from_pixel(400, 300, image::Rgb([255, 255, 255]));
        blank.save(&inp).unwrap();
        blank.save(&out_png).unwrap();
        std::fs::write(pmeta.join("typeset.png"), vec![1u8; 256]).unwrap();

        let job = rt
            .db
            .enqueue_job(&inp, &out_zip, Some(&out_zip), &json!({"title":"Sample"}))
            .unwrap();
        rt.db
            .finish_job(&job.id, "COMPLETED", "DONE", 1.0, 0, None)
            .unwrap();
        let image_id = "img-test-001";
        {
            let conn = rt.db.open().unwrap();
            conn.execute(
                "INSERT INTO images(id, job_id, filename, width, height, status, output_path, metadata_path, region_count)
                 VALUES(?, ?, '001.png', 400, 300, 'COMPLETED', ?, ?, 0)",
                params![
                    image_id,
                    job.id,
                    out_png.to_string_lossy().to_string(),
                    pmeta.to_string_lossy().to_string()
                ],
            )
            .unwrap();
        }

        let app = build_router(rt.clone());

        // 1. POST manual region
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/images/{image_id}/regions"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"translation":"Halo Dunia","x":40,"y":50,"width":200,"height":80,"fontSize":24,"fontStyle":"bold_italic","cleanBackground":true}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let created_bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let created: Value = serde_json::from_slice(&created_bytes).unwrap();
        let region_id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["metadata"]["editor_font_style"], "bold_italic");
        assert_eq!(created["metadata"]["is_manual"], true);

        // 2. PATCH moved bbox + italic fontStyle, then POST render (persists meta["bbox"])
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri(format!("/api/regions/{region_id}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"translation":"Tes Pindah","x":100,"y":120,"width":180,"height":70,"fontStyle":"italic"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/images/{image_id}/render"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(format!(r#"{{"regionId":"{region_id}"}}"#)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let stored_meta: Value = {
            let conn = rt.db.open().unwrap();
            let raw: String = conn
                .query_row(
                    "SELECT metadata_json FROM regions WHERE id=?",
                    params![region_id],
                    |r| r.get(0),
                )
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        assert_eq!(stored_meta["bbox"]["x"], 100);
        assert_eq!(stored_meta["bbox"]["y"], 120);
        assert_eq!(stored_meta["editor_font_style"], "italic");

        // 3. DELETE region
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/api/regions/{region_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let region_count: i64 = rt
            .db
            .open()
            .unwrap()
            .query_row(
                "SELECT region_count FROM images WHERE id=?",
                params![image_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(region_count, 0);

        // 4. POST /api/system/cleanup reclaims redundant typeset.png
        let res = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/system/cleanup")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let clean_bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let clean: Value = serde_json::from_slice(&clean_bytes).unwrap();
        assert_eq!(clean["files_removed"], 1);
        assert!(!pmeta.join("typeset.png").exists());
        assert!(out_png.exists());
    }

    #[tokio::test]
    async fn comic_raw_link_and_book_bound_local_enqueue_preserve_book_identity() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::from_env();
        cfg.root_dir = dir.path().to_path_buf();
        cfg.db_path = dir.path().join("translator.sqlite3");
        cfg.jobs_dir = dir.path().join("jobs");
        cfg.incoming_dir = dir.path().join("incoming");
        cfg.memory_dir = dir.path().join("memory");
        cfg.memory_analysis_dir = dir.path().join("memory-analysis");
        cfg.raw_downloads_dir = dir.path().join("raw-downloads");
        cfg.api_token = None;
        let workspace_assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        cfg.typeset_font = workspace_assets.join("fonts/wildwords/CC Wild Words Roman.ttf");
        cfg.typeset_font_italic = workspace_assets.join("fonts/wildwords/CC Wild Words Italic.ttf");
        cfg.typeset_font_bold_italic =
            workspace_assets.join("fonts/wildwords/CC Wild Words Bold Italic.ttf");
        cfg.logo_stamp_path = workspace_assets.join("branding/watermark.png");
        let rt = PipelineRuntime::build(cfg).unwrap();
        let app = build_router(rt.clone());

        // 1. Create a Book in Rak Komik
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/comics")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"title":"The Devil and the Ice Witch","category":"manhwa"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let book: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        let comic_id = book["id"].as_str().unwrap().to_string();

        // 2. PUT & GET /api/comics/{id}/raw-link
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri(format!("/api/comics/{comic_id}/raw-link"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"source":"thunder","manga_id":"devil-ice-123","raw_title":"Devil & Ice"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/comics/{comic_id}/raw-link"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let link_val: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(link_val["linked"], true);
        assert_eq!(link_val["link"]["source"], "thunder");
        assert_eq!(link_val["link"]["manga_id"], "devil-ice-123");

        // Ensure GET /api/settings hides internal comic_raw_link:* keys
        let res = app
            .clone()
            .oneshot(Request::builder().uri("/api/settings").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let settings_val: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert!(
            !settings_val
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["key"].as_str().unwrap_or("").starts_with("comic_raw_link:"))
        );

        // 3. Stage a local RAW folder with a DIFFERENT raw slug ("devil-ice-alt") and enqueue bound to comic_id
        let ch_dir = dir.path().join("raw-downloads/devil-ice-alt/chapter-28");
        std::fs::create_dir_all(&ch_dir).unwrap();
        image::RgbImage::from_pixel(64, 64, image::Rgb([255, 255, 255]))
            .save(ch_dir.join("001.png"))
            .unwrap();

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/downloader/enqueue-local")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(format!(
                        r#"{{"comic_id":"{comic_id}","slug":"devil-ice-alt","chapter_dir":"chapter-28","title":"Devil & Ice","chapter":"28"}}"#
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let job: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(job["options"]["comic_id"], comic_id);
        assert_eq!(job["options"]["comic_title"], "The Devil and the Ice Witch");
        assert_eq!(job["options"]["title_slug"], "the-devil-and-the-ice-witch");
    }

    #[tokio::test]
    async fn comic_raw_language_persistence_and_settings_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let rt = test_runtime(dir.path(), None);
        let app = build_router(rt.clone());

        // 1. Create a comic with initial Korean RAW language
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/comics")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"title":"Lookism Raw KR","category":"manhwa","raw_language":"ko"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::CREATED);
        let created: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(created["raw_language"], "ko");
        let comic_id = created["id"].as_str().unwrap().to_string();

        // 2. Language-only PATCH (no title needed) switches to Japanese RTL
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PATCH)
                    .uri(format!("/api/comics/{comic_id}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"raw_language":"ja"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let patched: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert_eq!(patched["raw_language"], "ja");
        assert_eq!(patched["title"], "Lookism Raw KR");

        // 3. GET /api/comics returns persisted raw_language
        let res = app
            .clone()
            .oneshot(Request::builder().uri("/api/comics").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let comics: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        let found = comics
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"].as_str() == Some(comic_id.as_str()))
            .unwrap();
        assert_eq!(found["raw_language"], "ja");

        // 4. GET /api/settings hides internal comic_raw_lang:* keys
        let res = app
            .oneshot(Request::builder().uri("/api/settings").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let settings: Value = serde_json::from_slice(
            &axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap(),
        )
        .unwrap();
        assert!(
            !settings
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["key"].as_str().unwrap_or("").starts_with("comic_raw_lang:"))
        );
    }
}


