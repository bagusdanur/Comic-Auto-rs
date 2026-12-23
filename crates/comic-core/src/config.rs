use std::collections::HashMap;
use std::env;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub root_dir: PathBuf,
    pub db_path: PathBuf,
    pub jobs_dir: PathBuf,
    pub incoming_dir: PathBuf,
    pub memory_dir: PathBuf,
    pub memory_analysis_dir: PathBuf,
    pub api_host: String,
    pub api_port: u16,
    pub api_token: Option<String>,
    pub ocr_det_model: PathBuf,
    pub ocr_rec_model: PathBuf,
    pub ocr_dict_path: PathBuf,
    pub ocr_cls_model: Option<PathBuf>,
    pub ctd_model: Option<PathBuf>,
    pub ocr_detector_mode: String,
    pub lama_model: PathBuf,
    pub migan_model: Option<PathBuf>,
    pub inpaint_backend: String,
    pub onnx_threads: usize,
    pub model_idle_unload_secs: u64,
    pub tile_height: u32,
    pub tile_overlap: u32,
    pub ocr_confidence_threshold: f32,
    pub ocr_retry_confidence_below: f32,
    pub min_free_ram_mb: u64,
    pub min_free_disk_mb: u64,
    pub pause_load_1m: f64,
    pub poll_interval_secs: u64,
    pub default_provider: String,
    pub ninerouter_base_url: String,
    pub ninerouter_model: String,
    pub ninerouter_fallback_models: Vec<String>,
    pub ninerouter_api_key: String,
    pub ninerouter_chunk_size: usize,
    pub deepseek_base_url: String,
    pub deepseek_model: String,
    pub deepseek_api_key: String,
    pub gemini_model: String,
    pub gemini_api_key: String,
    pub openai_compat_base_url: String,
    pub openai_compat_model: String,
    pub openai_compat_api_key: String,
    pub typeset_font: PathBuf,
    pub typeset_font_italic: PathBuf,
    pub typeset_font_bold_italic: PathBuf,
    pub typeset_font_alt: PathBuf,
    pub typeset_min_font_size: u32,
    pub typeset_max_font_size: u32,
    pub typeset_min_scale_ratio: f32,
    pub logo_stamp_enabled: bool,
    pub logo_stamp_path: PathBuf,
    pub logo_stamp_opacity: f32,
    pub logo_stamp_width_pct: f32,
    pub logo_stamp_min_width: u32,
    pub logo_stamp_max_width: u32,
    pub logo_stamp_corner: String,
    pub logo_stamp_outline: u32,
    pub logo_stamp_outline_rgb: [u8; 3],
    pub raw_api_url: String,
    pub raw_api_key: String,
    pub raw_downloads_dir: PathBuf,
}

impl AppConfig {
    pub fn from_env() -> Self {
        let _ = dotenvy::dotenv();
        let root_dir = env::var("COMIC_AUTO_ROOT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

        // Also parse optional `.env.9router` for parity with production VPS.
        let env_9router = load_kv_file(&root_dir.join(".env.9router"));
        let env_or = |key: &str, default: &str| -> String {
            env::var(key)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .or_else(|| env_9router.get(key).cloned().filter(|v| !v.trim().is_empty()))
                .unwrap_or_else(|| default.to_string())
        };

        let resolve_rel = |p: &str| -> PathBuf {
            let pb = PathBuf::from(p);
            if pb.is_absolute() {
                pb
            } else {
                root_dir.join(pb)
            }
        };

        let api_token = env::var("TRANSLATOR_API_TOKEN")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::fs::read_to_string(root_dir.join(".api-token"))
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });

        let fallback_models: Vec<String> = env_or("NINEROUTER_FALLBACK_MODELS", "")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let outline_rgb = parse_rgb(&env_or("LOGO_STAMP_OUTLINE_COLOR", "0,0,0")).unwrap_or([0, 0, 0]);

        let lama_default = {
            let local = root_dir.join("models/lama.onnx");
            if local.exists() {
                local
            } else {
                root_dir.join("vendor/xianscan/ml/models/lama.onnx")
            }
        };

        let ctd_default = [
            "models/ctd-int8.onnx",
            "models/comic-text-detector.onnx",
            "models/comictextdetector.pt.onnx",
            "vendor/xianscan/ml/models/comictextdetector.pt.onnx",
        ]
        .into_iter()
        .map(|p| root_dir.join(p))
        .find(|p| p.is_file());

        let migan_default = [
            "models/migan_pipeline_v2.onnx",
            "models/migan.onnx",
        ]
        .into_iter()
        .map(|p| root_dir.join(p))
        .find(|p| p.is_file());

        Self {
            db_path: resolve_rel(&env_or("TRANSLATOR_DB", "data/translator.sqlite3")),
            jobs_dir: resolve_rel(&env_or("TRANSLATOR_JOBS_DIR", "data/jobs")),
            incoming_dir: resolve_rel(&env_or("TRANSLATOR_INCOMING_DIR", "data/incoming")),
            memory_dir: resolve_rel(&env_or("TRANSLATOR_MEMORY_DIR", "data/memory")),
            memory_analysis_dir: resolve_rel(&env_or(
                "TRANSLATOR_MEMORY_ANALYSIS_DIR",
                "data/memory-analysis",
            )),
            api_host: env_or("TRANSLATOR_API_HOST", "127.0.0.1"),
            api_port: env_or("TRANSLATOR_API_PORT", "3210").parse().unwrap_or(3210),
            api_token,
            ocr_det_model: resolve_rel(&env_or("OCR_DET_MODEL", "models/ocr/det.onnx")),
            ocr_rec_model: resolve_rel(&env_or("OCR_REC_MODEL", "models/ocr/rec.onnx")),
            ocr_dict_path: resolve_rel(&env_or("OCR_DICT_PATH", "models/ocr/dict.txt")),
            ocr_cls_model: env::var("OCR_CLS_MODEL")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|s| resolve_rel(&s)),
            ctd_model: env::var("CTD_MODEL_PATH")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|s| resolve_rel(&s))
                .or(ctd_default),
            ocr_detector_mode: env_or("OCR_DETECTOR_MODE", "auto").to_ascii_lowercase(),
            lama_model: env::var("LAMA_MODEL_PATH")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|s| resolve_rel(&s))
                .unwrap_or(lama_default),
            migan_model: env::var("MIGAN_MODEL_PATH")
                .ok()
                .filter(|s| !s.is_empty())
                .map(|s| resolve_rel(&s))
                .or(migan_default),
            inpaint_backend: env_or("INPAINT_BACKEND", "auto").to_ascii_lowercase(),
            onnx_threads: env_or("TRANSLATOR_MAX_CPU_THREADS", "2")
                .parse()
                .unwrap_or(2)
                .clamp(1, 8),
            model_idle_unload_secs: env_or("MODEL_IDLE_UNLOAD_SECONDS", "180")
                .parse()
                .unwrap_or(180),
            tile_height: env_or("TRANSLATOR_TILE_HEIGHT", "1600").parse().unwrap_or(1600),
            tile_overlap: env_or("TRANSLATOR_TILE_OVERLAP", "200").parse().unwrap_or(200),
            ocr_confidence_threshold: env_or("OCR_CONFIDENCE_THRESHOLD", "0.75")
                .parse()
                .unwrap_or(0.75),
            ocr_retry_confidence_below: env_or("OCR_RETRY_CONFIDENCE_BELOW", "0.75")
                .parse()
                .unwrap_or(0.75),
            min_free_ram_mb: env_or("TRANSLATOR_MIN_FREE_RAM_MB", "768")
                .parse()
                .unwrap_or(768),
            min_free_disk_mb: env_or("TRANSLATOR_MIN_FREE_DISK_MB", "1024")
                .parse()
                .unwrap_or(1024),
            pause_load_1m: env_or("TRANSLATOR_PAUSE_LOAD_1M", "3.50")
                .parse()
                .unwrap_or(3.50),
            poll_interval_secs: env_or("TRANSLATOR_POLL_INTERVAL_SECONDS", "3")
                .parse()
                .unwrap_or(3),
            default_provider: env_or("TRANSLATION_PROVIDER", "9router"),
            ninerouter_base_url: env_or("NINEROUTER_BASE_URL", "http://127.0.0.1:20128/v1"),
            ninerouter_model: env_or("NINEROUTER_MODEL", "ag/gemini-3.5-flash-low"),
            ninerouter_fallback_models: fallback_models,
            ninerouter_api_key: env_or("NINEROUTER_API_KEY", ""),
            ninerouter_chunk_size: env_or("NINEROUTER_CHUNK_SIZE", "8").parse().unwrap_or(8),
            deepseek_base_url: env_or("DEEPSEEK_BASE_URL", "https://api.deepseek.com"),
            deepseek_model: env_or("DEEPSEEK_MODEL", "deepseek-chat"),
            deepseek_api_key: env_or("DEEPSEEK_API_KEY", ""),
            gemini_model: env_or("GEMINI_MODEL", "gemini-2.5-flash"),
            gemini_api_key: env_or("GEMINI_API_KEY", ""),
            openai_compat_base_url: env_or(
                "OPENAI_COMPATIBLE_BASE_URL",
                "https://api.openai.com/v1",
            ),
            openai_compat_model: env_or("OPENAI_COMPATIBLE_MODEL", "gpt-4o-mini"),
            openai_compat_api_key: env_or("OPENAI_COMPATIBLE_API_KEY", ""),
            typeset_font: resolve_rel(&env_or(
                "TYPESET_FONT",
                "assets/fonts/wildwords/CC Wild Words Roman.ttf",
            )),
            typeset_font_italic: resolve_rel(&env_or(
                "TYPESET_FONT_ITALIC",
                "assets/fonts/wildwords/CC Wild Words Italic.ttf",
            )),
            typeset_font_bold_italic: resolve_rel(&env_or(
                "TYPESET_FONT_BOLD_ITALIC",
                "assets/fonts/wildwords/CC Wild Words Bold Italic.ttf",
            )),
            typeset_font_alt: resolve_rel(&env_or(
                "TYPESET_FONT_ALTERNATE",
                "assets/fonts/animeace/animeace2bb_tt/animeace2_reg.ttf",
            )),
            typeset_min_font_size: env_or("TYPESET_MIN_FONT_SIZE", "14").parse().unwrap_or(14),
            typeset_max_font_size: env_or("TYPESET_MAX_FONT_SIZE", "42").parse().unwrap_or(42),
            typeset_min_scale_ratio: env_or("TYPESET_MIN_SCALE_RATIO", "0.52")
                .parse()
                .unwrap_or(0.52),
            logo_stamp_enabled: matches!(
                env_or("LOGO_STAMP_ENABLED", "1").to_ascii_lowercase().as_str(),
                "1" | "true" | "on" | "yes"
            ),
            logo_stamp_path: resolve_rel(&env_or(
                "LOGO_STAMP_PATH",
                "assets/branding/watermark.png",
            )),
            logo_stamp_opacity: env_or("LOGO_STAMP_OPACITY", "0.95")
                .parse::<f32>()
                .unwrap_or(0.95)
                .clamp(0.05, 1.0),
            logo_stamp_width_pct: env_or("LOGO_STAMP_WIDTH_PCT", "0.30")
                .parse::<f32>()
                .unwrap_or(0.30)
                .clamp(0.05, 0.50),
            logo_stamp_min_width: env_or("LOGO_STAMP_MIN_WIDTH", "180").parse().unwrap_or(180),
            logo_stamp_max_width: env_or("LOGO_STAMP_MAX_WIDTH", "520").parse().unwrap_or(520),
            logo_stamp_corner: env_or("LOGO_STAMP_CORNER", "left").to_ascii_lowercase(),
            logo_stamp_outline: env_or("LOGO_STAMP_OUTLINE", "6").parse().unwrap_or(6),
            logo_stamp_outline_rgb: outline_rgb,
            raw_api_url: {
                let dl_root = env::var("RAW_DOWNLOADER_DIR")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        let vps = PathBuf::from("/data/workspace/downloader");
                        if vps.is_dir() {
                            vps
                        } else {
                            root_dir.join("downloader")
                        }
                    });
                let raw_env = load_kv_file(&dl_root.join("raw.env"));
                env::var("RAW_API_URL")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .or_else(|| raw_env.get("RAW_API_URL").cloned().filter(|v| !v.trim().is_empty()))
                    .unwrap_or_default()
                    .trim_end_matches('/')
                    .to_string()
            },
            raw_api_key: {
                let dl_root = env::var("RAW_DOWNLOADER_DIR")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| {
                        let vps = PathBuf::from("/data/workspace/downloader");
                        if vps.is_dir() {
                            vps
                        } else {
                            root_dir.join("downloader")
                        }
                    });
                let raw_env = load_kv_file(&dl_root.join("raw.env"));
                env::var("RAW_API_KEY")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .or_else(|| raw_env.get("RAW_API_KEY").cloned().filter(|v| !v.trim().is_empty()))
                    .unwrap_or_default()
            },
            raw_downloads_dir: env::var("RAW_DOWNLOADS_DIR")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(|s| resolve_rel(&s))
                .unwrap_or_else(|| {
                    let vps_dl = PathBuf::from("/data/workspace/downloader/downloads");
                    if vps_dl.is_dir() || PathBuf::from("/data/workspace/downloader").is_dir() {
                        vps_dl
                    } else {
                        root_dir.join("data/downloads")
                    }
                }),
            root_dir,
        }
    }
}

pub fn load_kv_file(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return map;
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
            map.insert(k.trim().to_string(), val);
        }
    }
    map
}

fn parse_rgb(raw: &str) -> Option<[u8; 3]> {
    let parts: Vec<u8> = raw
        .split(',')
        .filter_map(|s| s.trim().parse::<u8>().ok())
        .collect();
    if parts.len() >= 3 {
        Some([parts[0], parts[1], parts[2]])
    } else {
        None
    }
}
